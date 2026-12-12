//! Review fixes: reload warnings and fingerprint, fail-closed trust and pin, one writer, spawn list, atomic migrate.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;
use tempfile::TempDir;
use teff_core::agents::{migrate, trust, trust_cmd};
use teff_core::commands::{Command, CommandSpec, Registry, complain};
use teff_core::config::schema::Enforce;
use teff_core::contract::main_policy;
use teff_core::config::{self, Library, ProjectRef, Settings, TeffHome, TrustState};
use teff_core::engine::{CommandCx, DirectPipeline, EngineError, Pipeline, Shared, Turn};
use teff_core::protocol::{AgentId, Event, FrontEnd, Op, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::subagents::{Leases, Manager, SpawnTools};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_core::tool::{AgentInfo, Tool, ToolProvider, WriteSet};
use teff_core::workflow::reload::{ReloadState, Reloaded, fingerprint};

const WEAKEN_TAIL: &str = "would weaken a blocking rule; ignored until the project is trusted";
const RELOADED_BY_COMMAND: &str = "reload done";

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

/// A global folder and a project folder in one temporary folder.
struct Rig {
    _tmp: TempDir,
    home: TeffHome,
    project: ProjectRef,
    library: Library,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Rig { _tmp: tmp, home, project, library }
    }

    fn global(&self, rel: &str, text: &str) -> PathBuf {
        put(&self.home.root().join(rel), text)
    }

    fn project(&self, rel: &str, text: &str) -> PathBuf {
        put(&self.project.root.join(rel), text)
    }

    fn load(&self) -> Settings {
        config::load_with_sources(&self.home, &self.project, &self.library, &self.project.root).unwrap().0
    }
}

struct Capture(Arc<Mutex<Option<Arc<Shared>>>>);

impl Pipeline for Capture {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        *self.0.lock().unwrap() = Some(t.shared().clone());
        DirectPipeline.turn(t, prompt)
    }
}

/// `/reload-now`: the reload a settings command runs, then one line to wait for.
struct ReloadNow(CommandSpec);

impl Command for ReloadNow {
    fn spec(&self) -> &CommandSpec {
        &self.0
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match cx.reload_changed() {
                Ok(_) => complain(cx, RELOADED_BY_COMMAND),
                Err(e) => complain(cx, &e),
            }
        })
    }
}

/// An open session, its roots and the shared state of its last turn.
struct Session {
    _tmp: TempDir,
    home: PathBuf,
    project: PathBuf,
    front: FrontEnd,
    handle: SessionHandle,
    shared: Arc<Mutex<Option<Arc<Shared>>>>,
}

impl Session {
    fn open() -> Session {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&project_dir).unwrap();
        let p = prepare_in(TeffHome::at(tmp.path().join("home")), &project_dir).unwrap();
        let (home, project) = (p.home.root().to_path_buf(), p.project.root.clone());
        let shared: Arc<Mutex<Option<Arc<Shared>>>> = Arc::new(Mutex::new(None));
        let script = ScriptedProvider::new(vec![text_reply("ok"), text_reply("ok"), text_reply("ok")]);
        let models = StaticModels::new(Arc::new(script));
        let capture = Capture(shared.clone());
        let (front, handle) = open(
            p,
            SessionOptions {
                approvals: Approvals::DenyAll,
                builder: Some(Box::new(move |b| {
                    b.models(Arc::new(models));
                    b.pipeline(Arc::new(capture));
                    b.get::<Registry>()
                        .expect("the registry is installed")
                        .register(Arc::new(ReloadNow(CommandSpec::new("reload-now", "reload", "/reload-now"))));
                })),
                ..Default::default()
            },
        )
        .unwrap();
        Session { _tmp: tmp, home, project, front, handle, shared }
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(10), self.front.events.recv()).await.expect("an event within 10s").expect("events stay open")
    }

    /// Sends one prompt and returns the events up to `TurnEnded`.
    async fn turn(&mut self) -> Vec<Event> {
        self.front.ops.send(Op::UserPrompt { text: "hello".into(), images: vec![] }).await.unwrap();
        let mut events = Vec::new();
        loop {
            let event = self.next().await;
            let ended = matches!(event, Event::TurnEnded { .. });
            events.push(event);
            if ended {
                return events;
            }
        }
    }

    async fn close(self) {
        self.front.ops.send(Op::Shutdown).await.unwrap();
        drop(self.front);
        tokio::time::timeout(Duration::from_secs(10), self.handle.wait()).await.unwrap().unwrap();
    }
}

fn status_verbs(events: &[Event]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, .. } if verb.starts_with("reload") => Some(verb.as_str()),
            _ => None,
        })
        .collect()
}

// Behaviour 1: a turn-boundary reload says what it ignored, after the reload status.
#[tokio::test]
async fn boundary_reload_reports_ignored_keys() {
    let mut s = Session::open();
    s.turn().await;
    put(&s.project.join(".teff").join("workflow.toml"), "preset = \"mine\"\n");
    put(&s.project.join(".teff").join("workflows").join("mine.toml"), "[agents.orchestrator.deviation]\nrequire_reason = \"off\"\n");
    let events = s.turn().await;

    assert_eq!(status_verbs(&events), ["reloaded"], "{events:?}");
    let status = events.iter().position(|e| matches!(e, Event::Status { verb, .. } if verb == "reloaded")).unwrap();
    let warning = events
        .iter()
        .position(|e| matches!(e, Event::Error { message } if message.ends_with(WEAKEN_TAIL) && message.contains("deviation.require_reason")))
        .unwrap_or_else(|| panic!("the ignored key is not reported: {events:?}"));
    let started = events.iter().position(|e| matches!(e, Event::TurnStarted { .. })).unwrap();
    assert!(status < warning && warning < started, "{events:?}");
    s.close().await;
}

// Behaviour 2: a reload that changed no merged key gives no reason at all.
#[test]
fn reload_without_key_change_has_no_reason() {
    let done = Reloaded { preset: "classic".into(), keys: Vec::new(), problem: None, warnings: Vec::new() };
    let Event::Status { verb, reason, .. } = done.event() else { panic!("the reload says it with a status event") };
    assert_eq!(verb, "reloaded");
    assert_eq!(reason, None);
}

// Behaviour 2: a reload by a command stores the fingerprint, so the next turn does not reload again.
#[tokio::test]
async fn slash_reload_refreshes_the_fingerprint() {
    let mut s = Session::open();
    s.turn().await;
    put(&s.home.join("workflow.toml"), "version = 2\n[review]\nwhen = \"per_wave\"\n");
    s.front.ops.send(Op::SlashCommand { name: "reload-now".into(), args: String::new() }).await.unwrap();
    loop {
        if let Event::Error { message } = s.next().await {
            assert_eq!(message, RELOADED_BY_COMMAND);
            break;
        }
    }
    let shared = s.shared.lock().unwrap().clone().expect("the turn reached the pipeline");
    let state = shared.get::<ReloadState>().expect("the session registers its reload state");
    assert_eq!(*state.fingerprint.lock().unwrap(), fingerprint(&s.home, &s.project));

    let events = s.turn().await;
    assert!(status_verbs(&events).is_empty(), "{events:?}");
    s.close().await;
}

// Behaviour 3: a value that cannot be compared with the value below is dropped like a looser one.
#[test]
fn incomparable_weakening_is_dropped() {
    let rig = Rig::new();
    rig.project(".teff/workflow.toml", "preset = \"mine\"\n");
    rig.project(".teff/workflows/mine.toml", "[agents.orchestrator.deviation]\nrequire_reason = [\"off\"]\n");
    let settings = rig.load();
    assert_eq!(settingmain_policy(&s).require_reason, Enforce::Warn);
    let dropped: Vec<&String> = settings.warnings.iter().filter(|w| w.ends_with(WEAKEN_TAIL)).collect();
    assert_eq!(dropped.len(), 1, "{:?}", settings.warnings);
    assert!(dropped[0].contains("deviation.require_reason"), "{}", dropped[0]);
}

/// Answers yes after rewriting `file`, as an edit made while the question is open.
struct EditThenYes {
    file: PathBuf,
}

impl trust_cmd::TrustIo for EditThenYes {
    fn is_terminal(&self) -> bool {
        true
    }

    fn ask(&mut self, _question: &str) -> Option<String> {
        fs::write(&self.file, "exec = [\"*\"]\n").unwrap();
        Some("y".into())
    }

    fn say(&mut self, _line: &str) {}
}

// Behaviour 4: the pin covers the bytes that were shown, so a later edit needs approval again.
#[test]
fn pin_covers_the_shown_files() {
    let rig = Rig::new();
    let file = rig.project(".teff/agents/explore.finder.toml", "description = \"finds\"\n");
    let mut io = EditThenYes { file };
    assert_eq!(trust_cmd::run(&mut io, &rig.library, &rig.project, false), 0);
    let state = trust::state(&rig.library, &rig.project).unwrap();
    assert!(matches!(state, TrustState::NeedsApproval { .. }), "{state:?}");
}

fn ws(entries: &[&str]) -> WriteSet {
    WriteSet { entries: entries.iter().map(|e| (*e).to_string()).collect() }
}

// Behaviour 5: under one writer, a lazy file lease is refused while another agent holds any lease.
#[test]
fn single_writer_extend_blocks_a_second_agent() {
    let (first, second) = (AgentId("worker-1".into()), AgentId("worker-2".into()));
    let leases = Leases::single_writer();
    assert!(leases.try_acquire(&first, &ws(&["a.rs"])));
    assert!(leases.try_acquire(&second, &ws(&[])));
    assert_eq!(leases.extend(&second, "b.rs"), Err(first.clone()));
    assert_eq!(leases.extend(&first, "c.rs"), Ok(()), "the holder still extends its own lease");
    leases.release(&first);
    assert_eq!(leases.extend(&second, "b.rs"), Ok(()));
}

fn spawn_tool(settings: &Settings) -> Arc<dyn Tool> {
    let agent = AgentInfo { role: Role::Orchestrator, depth: 0, writes: true, mcp: Vec::new(), skills: None };
    SpawnTools::new(Manager::new(1)).with_settings(settings).tools(&agent).pop().expect("the orchestrator has spawn")
}

// Behaviour 6: the model is told that writers never run side by side.
#[test]
fn spawn_description_says_one_writer() {
    let text = spawn_tool(&Rig::new().load()).def().description.clone();
    assert!(text.contains("writers run one at a time"), "{text}");
    assert!(!text.contains("overlapping write sets run one after another"), "{text}");
}

// Behaviour 7: a custom may_spawn list does not offer a user-only agent.
#[test]
fn custom_may_spawn_skips_user_only_agents() {
    let rig = Rig::new();
    rig.global("workflow.toml", "version = 2\n[agents.orchestrator]\nmay_spawn = [\"quiet\", \"loud\"]\n");
    rig.global("agents/explore.quiet.toml", "description = \"user only\"\nspawnable = false\n");
    rig.global("agents/explore.loud.toml", "description = \"may be spawned\"\n");
    let tool = spawn_tool(&rig.load());
    let names: Vec<&str> = tool.def().schema["properties"]["agents"]["items"]["properties"]["agent"]["enum"]
        .as_array()
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert_eq!(names, ["loud"]);
}

// Behaviour 8: the rewrite goes through a temporary file, so a failed one leaves the original whole.
#[test]
fn migrate_leaves_no_temp_file() {
    const TABLE: &str = "version = 2\n[agents.scout]\nbase = \"explore\"\ndescription = \"finds things\"\n";

    let rig = Rig::new();
    let workflow = rig.global("workflow.toml", TABLE);
    let temp = workflow.with_file_name(".workflow.toml.tmp");
    let report = migrate::run(rig.home.root(), &rig.project.root, false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    assert!(!fs::read_to_string(&workflow).unwrap().contains("agents.scout"));
    assert!(!temp.exists());

    let rig = Rig::new();
    let workflow = rig.global("workflow.toml", TABLE);
    // A folder in the temporary file's place makes its write fail.
    fs::create_dir_all(workflow.with_file_name(".workflow.toml.tmp")).unwrap();
    let report = migrate::run(rig.home.root(), &rig.project.root, false);
    assert_eq!(report.code, 1, "{:?}", report.lines);
    assert_eq!(fs::read_to_string(&workflow).unwrap(), TABLE);
}
