//! Workflow reload at the turn boundary, and trust over project workflow files: an unapproved project cannot weaken a blocking rule.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use config_common::Env;
use futures_util::future::BoxFuture;
use tempfile::TempDir;
use teff_core::config::{Settings, TeffHome, TrustState, trust_hash};
use teff_core::engine::{DirectPipeline, EngineError, Pipeline, Shared, Turn};
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, Op, Role};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_core::workflow::reload::{ReloadState, Reloaded, at_boundary, fingerprint};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, Usage};

const WEAKEN_TAIL: &str = "would weaken a blocking rule; ignored until the project is trusted";

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

/// A global folder and a project folder in one temporary folder.
struct Roots {
    _tmp: TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Roots {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        Roots { _tmp: tmp, home, project }
    }

    fn print(&self) -> String {
        fingerprint(&self.home, &self.project)
    }
}

/// Models that record every `reload` and otherwise answer like the scripted ones.
struct Spy {
    inner: StaticModels,
    reloads: Arc<Mutex<Vec<Arc<Settings>>>>,
}

impl Models for Spy {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err)
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.inner.choices()
    }

    fn reload(&self, settings: Arc<Settings>) {
        self.reloads.lock().unwrap().push(settings);
    }
}

struct Capture(Arc<Mutex<Option<Arc<Shared>>>>);

impl Pipeline for Capture {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        *self.0.lock().unwrap() = Some(t.shared().clone());
        DirectPipeline.turn(t, prompt)
    }
}

/// A session that ran one turn and ended, its shared state, and a reload state seeded with the files as they are.
struct Rig {
    _tmp: TempDir,
    shared: Arc<Shared>,
    state: ReloadState,
    reloads: Arc<Mutex<Vec<Arc<Settings>>>>,
}

impl Rig {
    async fn new() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&project_dir).unwrap();
        let p = prepare_in(TeffHome::at(tmp.path().join("home")), &project_dir).unwrap();
        let (home, project) = (p.home.clone(), p.project.clone());
        let slot: Arc<Mutex<Option<Arc<Shared>>>> = Arc::new(Mutex::new(None));
        let reloads: Arc<Mutex<Vec<Arc<Settings>>>> = Arc::new(Mutex::new(Vec::new()));
        let spy = Spy { inner: StaticModels::new(Arc::new(ScriptedProvider::new(vec![text_reply("ok")]))), reloads: reloads.clone() };
        let capture = Capture(slot.clone());
        let (mut front, handle) = open(
            p,
            SessionOptions {
                approvals: Approvals::DenyAll,
                builder: Some(Box::new(move |b| {
                    b.models(Arc::new(spy));
                    b.pipeline(Arc::new(capture));
                })),
                ..Default::default()
            },
        )
        .unwrap();
        front.ops.send(Op::UserPrompt { text: "hello".into(), images: vec![] }).await.unwrap();
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(10), front.events.recv()).await.expect("an event within 10s").expect("events stay open");
            match ev {
                Event::Error { message } => panic!("{message}"),
                Event::TurnEnded { .. } => break,
                _ => {}
            }
        }
        front.ops.send(Op::Shutdown).await.unwrap();
        drop(front);
        tokio::time::timeout(Duration::from_secs(10), handle.wait()).await.unwrap().unwrap();
        let shared = slot.lock().unwrap().clone().expect("the turn reached the pipeline");
        let rig = Rig { _tmp: tmp, shared, state: ReloadState::new(home, project), reloads };
        let seed = rig.print();
        *rig.state.fingerprint.lock().unwrap() = seed;
        rig
    }

    fn print(&self) -> String {
        fingerprint(self.state.home.root(), &self.state.project.root)
    }

    fn stored(&self) -> String {
        self.state.fingerprint.lock().unwrap().clone()
    }

    fn global(&self, rel: &str, text: &str) -> PathBuf {
        put(&self.state.home.root().join(rel), text)
    }

    fn project(&self, rel: &str, text: &str) -> PathBuf {
        put(&self.state.project.root.join(rel), text)
    }

    fn boundary(&self) -> Option<Reloaded> {
        at_boundary(&self.shared, &self.state)
    }

    fn reload_count(&self) -> usize {
        self.reloads.lock().unwrap().len()
    }
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rs_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

fn call_lines(text: &str) -> usize {
    text.lines().filter(|l| !l.trim_start().starts_with("//") && l.contains("at_boundary(")).count()
}

fn weaken_warnings(s: &Settings) -> Vec<&String> {
    s.warnings.iter().filter(|w| w.contains("would weaken")).collect()
}

fn assert_one_weaken_warning(s: &Settings, file: &Path, line: u32, key: &str) {
    let warnings = weaken_warnings(s);
    assert_eq!(warnings.len(), 1, "{:?}", s.warnings);
    let w = warnings[0];
    assert!(w.starts_with(&format!("{}:{line}: ", file.display())), "{w}");
    assert!(w.contains(key) && w.contains("off"), "{w}");
    assert!(w.ends_with(WEAKEN_TAIL), "{w}");
    assert!(matches!(s.trust, TrustState::NeedsApproval { .. }), "{:?}", s.trust);
}

// Spec item 1: the fingerprint follows the bytes of the workflow files.
#[test]
fn the_fingerprint_changes_with_a_byte_and_not_without() {
    let r = Roots::new();
    let empty = r.print();
    assert_eq!(empty.len(), 64, "{empty}");
    assert!(empty.chars().all(|c| c.is_ascii_hexdigit()), "{empty}");
    assert_eq!(empty, r.print(), "a missing file is skipped and the result is stable");

    let global = put(&r.home.join("workflow.toml"), "version = 2\n[review]\nwhen = \"per_wave\"\n");
    let one = r.print();
    assert_ne!(one, empty);
    put(&global, "version = 2\n[review]\nwhen = \"per_wave\"\n");
    assert_eq!(one, r.print(), "the same bytes give the same string");
    put(&global, "version = 2\n[review]\nwhen = \"per_wavf\"\n");
    let two = r.print();
    assert_ne!(two, one, "one changed byte changes the fingerprint");

    put(&r.project.join(".teff").join("workflow.toml"), "version = 2\n");
    let three = r.print();
    assert_ne!(three, two);
    put(&r.home.join("workflows").join("a.toml"), "[review]\nwhen = \"off\"\n");
    let four = r.print();
    assert_ne!(four, three);
    let local = put(&r.project.join(".teff").join("workflows").join("b.toml"), "[review]\nwhen = \"off\"\n");
    let five = r.print();
    assert_ne!(five, four);
    put(&r.project.join(".teff").join("workflows").join("notes.txt"), "not a workflow file\n");
    assert_eq!(five, r.print(), "only *.toml files count");
    fs::remove_file(&local).unwrap();
    assert_eq!(four, r.print(), "removing a file takes its bytes out again");
}

// Spec items 2 and 6: an unchanged file costs one hash and reloads nothing; the session start holds the fingerprint.
#[tokio::test]
async fn an_unchanged_file_does_not_reload() {
    let rig = Rig::new().await;
    let registered = rig.shared.get::<ReloadState>().expect("the session registers its reload state");
    assert_eq!(*registered.fingerprint.lock().unwrap(), rig.print(), "the start-up fingerprint is stored");
    assert_eq!(rig.boundary(), None);
    assert_eq!(rig.boundary(), None);
    assert_eq!(rig.reload_count(), 0);
}

// Spec items 3 and 6: a changed file reloads once, names its changed keys in the status event, and stores the new fingerprint.
#[tokio::test]
async fn a_changed_file_reloads_once_at_the_next_boundary() {
    let rig = Rig::new().await;
    rig.global("workflow.toml", "version = 2\n[review]\nwhen = \"per_wave\"\n");
    let reloaded = rig.boundary().expect("a changed file reloads at the next boundary");
    assert_eq!(reloaded.problem, None);
    assert!(!reloaded.preset.is_empty());
    assert!(reloaded.keys.iter().any(|k| k == "workflow.review.when"), "{:?}", reloaded.keys);
    assert!(reloaded.keys.len() <= 5, "{:?}", reloaded.keys);
    assert_eq!(rig.reload_count(), 1);
    assert_eq!(rig.reloads.lock().unwrap()[0].workflow.review.when, "per_wave");
    assert_eq!(rig.stored(), rig.print());

    let Event::Status { role, task, verb, target, reason } = reloaded.event() else { panic!("the reload says it with a status event") };
    assert_eq!((role, task, verb.as_str()), (Role::Orchestrator, None, "reloaded"));
    assert_eq!(target, format!("workflow {}", reloaded.preset));
    assert!(reason.is_some_and(|r| r.contains("workflow.review.when")));

    assert_eq!(rig.boundary(), None, "the next boundary finds nothing new");
    assert_eq!(rig.reload_count(), 1);
}

// Spec item 4: a broken file keeps the old settings, says why, and is not retried until it changes again.
#[tokio::test]
async fn a_broken_file_keeps_the_old_settings_and_says_why() {
    let rig = Rig::new().await;
    rig.project(".teff/workflow.toml", "version = 3\n");
    let failed = rig.boundary().expect("a broken file is reported");
    let problem = failed.problem.clone().expect("the first problem is named");
    assert!(!problem.is_empty());
    assert!(failed.keys.is_empty(), "{:?}", failed.keys);
    assert_eq!(rig.reload_count(), 0, "the old settings stay");
    assert_eq!(rig.stored(), rig.print(), "the new fingerprint is stored so the failure is not retried");

    let Event::Status { role, task, verb, target, reason } = failed.event() else { panic!("the failure is a status event") };
    assert_eq!((role, task, verb.as_str()), (Role::Orchestrator, None, "reload failed"));
    assert_eq!(target, format!("workflow {}", failed.preset));
    assert_eq!(reason, Some(problem));

    assert_eq!(rig.boundary(), None, "no retry until the file changes again");
    assert_eq!(rig.reload_count(), 0);

    rig.project(".teff/workflow.toml", "version = 2\n[review]\nwhen = \"per_wave\"\n");
    let fixed = rig.boundary().expect("a further edit is read");
    assert_eq!(fixed.problem, None);
    assert!(fixed.keys.iter().any(|k| k == "workflow.review.when"), "{:?}", fixed.keys);
    assert_eq!(rig.reload_count(), 1);
}

// Spec item 5: only `run_turn` calls `at_boundary`, before `TurnStarted`.
#[test]
fn reload_only_runs_from_run_turn() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let engine = fs::read_to_string(src.join("engine.rs")).unwrap();
    assert_eq!(call_lines(&engine), 1, "engine.rs calls at_boundary exactly once");

    let start = engine.find("async fn run_turn(").expect("run_turn is in engine.rs");
    let body = &engine[start..];
    let call = body.find("at_boundary(").expect("run_turn calls at_boundary");
    let started = body.find("Event::TurnStarted").expect("run_turn emits TurnStarted");
    assert!(call < started, "the reload runs before TurnStarted");
    assert!(body[..call].lines().skip(1).all(|l| !l.starts_with("fn ") && !l.starts_with("async fn ") && !l.starts_with("pub")), "the call sits inside run_turn");

    let mut files = Vec::new();
    rs_files(&src, &mut files);
    for file in files {
        if file.ends_with("engine.rs") || file.ends_with("reload.rs") {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(call_lines(&text), 0, "{} must not call at_boundary", file.display());
    }
}

// Spec item 7: project workflow files are part of the trust hash and its summary (a green guard on the stubs).
#[test]
fn workflow_files_are_part_of_the_trust_hash() {
    let env = Env::new();
    assert_eq!(trust_hash(env.root()), None);
    let file = env.write_project(".teff/workflows/mine.toml", "[review]\nwhen = \"per_wave\"\n");
    let first = trust_hash(env.root()).expect("a project workflow file is on the trusted surface");
    let TrustState::NeedsApproval { summary } = env.load().0.trust else { panic!("an unpinned workflow file needs approval") };
    assert!(
        summary.iter().any(|l| l == "workflow file .teff/workflows/mine.toml" || l == "workflows/mine.toml: workflow file"),
        "{summary:?}"
    );

    env.write_project(".teff/workflows/mine.toml", "[review]\nwhen = \"per_plan\"\n");
    let second = trust_hash(env.root()).unwrap();
    assert_ne!(first, second, "a changed byte changes the hash");
    env.approve();
    assert_eq!(env.load().0.trust, TrustState::Trusted);
    env.write_project(".teff/workflows/other.toml", "[review]\nwhen = \"off\"\n");
    assert_ne!(trust_hash(env.root()).unwrap(), second, "a new file changes the hash");
    assert!(matches!(env.load().0.trust, TrustState::NeedsApproval { .. }));
    fs::remove_file(&file).unwrap();
    assert!(trust_hash(env.root()).is_some());
}

// Spec items 8 and 11: an unapproved project file loses a value that weakens a blocking rule, with one warning.
#[test]
fn an_unapproved_project_file_cannot_weaken_a_blocking_rule() {
    let env = Env::new();
    env.project_toml("preset = \"mine\"\n");
    env.write_project(".teff/workflows/mine.toml", "[agents.orchestrator.deviation]\nrequire_reason = \"off\"\n");
    let Err(error) = env.try_load() else { panic!("an agent table in a workflow file is refused") };
    let refused = error.to_string();
    assert!(refused.contains("workflow.agents.orchestrator.deviation.require_reason"), "{refused}");
    let path = env.write_project(".teff/workflows/mine.toml", "[review]\ndiff_check = \"off\"\n");
    let (s, _) = env.load();
    assert_eq!(s.workflow.review.diff_check, "warn", "the value below stays");
    assert_one_weaken_warning(&s, &path, 2, "review.diff_check");
}

// Spec item 10: a value that only tightens is kept while unapproved, next to a dropped weakening one.
#[test]
fn a_tightening_value_is_kept_while_unapproved() {
    let env = Env::new();
    env.project_toml("preset = \"mine\"\n");
    let path = env.write_project(
        ".teff/workflows/mine.toml",
        "[review]\ndiff_check = \"off\"\n[gate]\npass = 0.95\n[budget]\nsession_usd = 1.0\n",
    );
    let (s, _) = env.load();
    assert_eq!(s.workflow.gate.pass, 0.95);
    assert_eq!(s.workflow.budget.session_usd, 1.0);
    assert_eq!(s.workflow.review.diff_check, "warn");
    assert_one_weaken_warning(&s, &path, 2, "review.diff_check");
}

// Spec item 9: once the pin matches, the weakening value applies in full and nothing is dropped.
#[test]
fn an_approved_project_applies_the_weakening_value() {
    let env = Env::new();
    env.project_toml("preset = \"mine\"\n");
    env.write_project(".teff/workflows/mine.toml", "[review]\ndiff_check = \"off\"\n");
    let (before, _) = env.load();
    assert_eq!(before.workflow.review.diff_check, "warn", "dropped until approved");
    env.approve();
    let (after, _) = env.load();
    assert_eq!(after.trust, TrustState::Trusted);
    assert_eq!(after.workflow.review.diff_check, "off");
    assert!(weaken_warnings(&after).is_empty(), "{:?}", after.warnings);
}

// Spec item 8: a project-origin file reached through a global file's extends chain is filtered too.
#[test]
fn a_project_file_in_a_global_extends_chain_is_filtered_too() {
    let env = Env::new();
    env.global_toml("preset = \"mine\"\n");
    env.write_home("workflows/mine.toml", "extends = \"shared\"\n[review]\nwhen = \"per_wave\"\n");
    let path = env.write_project(".teff/workflows/shared.toml", "[review]\ndiff_check = \"off\"\n");
    let (s, _) = env.load();
    assert_eq!(s.workflow.review.when, "per_wave", "the global file's own value applies");
    assert_eq!(s.workflow.review.diff_check, "warn");
    assert_one_weaken_warning(&s, &path, 2, "review.diff_check");
}
