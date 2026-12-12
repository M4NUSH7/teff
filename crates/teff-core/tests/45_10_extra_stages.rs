//! Extra stages: `[[stage]]` entries load, are checked field by field, and run after a built-in point.

#[path = "suite/config_common/mod.rs"]
mod config_common;
#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Mutex};

use config_common::Env as ConfigEnv;
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::config::schema::Registry;
use teff_core::config::{Settings, StageCfg};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::types::Size;
use teff_core::models::Models;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_core::workflow::stages::{Point, StageOutcome, declared, run_at, validate_entries};

const POINTS: &str = "plan, work, check, verify";
const FIELDS: &str = "id, after, run, agent, sizes, gate, max_rounds, timeout";

fn entry(text: &str) -> toml::Table {
    toml::from_str(text).unwrap()
}

fn problems(texts: &[&str]) -> Vec<String> {
    let entries: Vec<toml::Table> = texts.iter().map(|t| entry(t)).collect();
    validate_entries(&entries).iter().map(ToString::to_string).collect()
}

fn stage(id: &str, after: &str, run: &str) -> StageCfg {
    StageCfg { id: id.into(), after: after.into(), run: Some(run.into()), ..StageCfg::default() }
}

#[test]
fn a_stage_table_loads_into_the_typed_workflow() {
    let env = ConfigEnv::new();
    env.global_toml(
        "version = 2\n\n[[stage]]\nid = \"e2e\"\nafter = \"check\"\nrun = \"npm run e2e\"\nsizes = [\"large\"]\ngate = \"block\"\n\n[[stage]]\nid = \"lint\"\nafter = \"work\"\nrun = \"npm run lint\"\n",
    );
    let (settings, _) = env.load();
    let stages = &settings.workflow.stage;
    assert_eq!(stages.len(), 2, "{stages:?}");
    assert_eq!(
        stages[0],
        StageCfg {
            id: "e2e".into(),
            after: "check".into(),
            run: Some("npm run e2e".into()),
            agent: None,
            sizes: vec!["large".into()],
            gate: "block".into(),
            max_rounds: 3,
            timeout_ms: 600_000,
        }
    );
    assert!(stages[1].sizes.is_empty(), "an absent sizes means all three");
    assert_eq!((stages[1].gate.as_str(), stages[1].max_rounds, stages[1].timeout_ms), ("block", 3, 600_000));
}

#[test]
fn stage_layers_concatenate_base_first() {
    let env = ConfigEnv::new();
    env.global_toml("version = 2\n\n[[stage]]\nid = \"first\"\nafter = \"plan\"\nrun = \"echo one\"\n");
    env.project_toml("version = 2\n\n[[stage]]\nid = \"second\"\nafter = \"verify\"\nrun = \"echo two\"\n");
    env.approve();
    let (settings, _) = env.load();
    let ids: Vec<&str> = settings.workflow.stage.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["first", "second"]);
}

#[test]
fn an_id_that_is_a_built_in_stage_is_refused() {
    for id in ["plan", "work", "check", "verify", "checkpoint"] {
        let found = problems(&[&format!("id = \"{id}\"\nafter = \"work\"\nrun = \"true\"\n")]);
        assert_eq!(found.len(), 1, "{id}: {found:?}");
        assert!(found[0].starts_with(&format!("stage {id}: ")), "{id}: {found:?}");
    }
    let entries = [entry("id = \"check\"\nafter = \"work\"\nrun = \"true\"\n")];
    let all = validate_entries(&entries);
    assert_eq!((all[0].index, all[0].key.as_str(), all[0].found.as_str()), (0, "id", "check"));
    assert_eq!(problems(&["id = \"Bad_Id\"\nafter = \"work\"\nrun = \"true\"\n"]).len(), 1);
    let twice = problems(&["id = \"a\"\nafter = \"work\"\nrun = \"true\"\n", "id = \"a\"\nafter = \"work\"\nrun = \"true\"\n"]);
    assert_eq!(twice.len(), 1, "a repeated id is one problem: {twice:?}");
    assert!(problems(&["id = \"fine-1\"\nafter = \"work\"\nrun = \"true\"\n"]).is_empty());
}

#[test]
fn after_is_required_and_limited_to_four_points() {
    for text in ["id = \"e2e\"\nrun = \"true\"\n", "id = \"e2e\"\nafter = \"checkpoint\"\nrun = \"true\"\n"] {
        let entries = [entry(text)];
        let all = validate_entries(&entries);
        assert_eq!(all.len(), 1, "{all:?}");
        assert_eq!((all[0].key.as_str(), all[0].accepted.as_str()), ("after", POINTS), "{text}");
        assert!(all[0].to_string().starts_with("stage e2e: "), "{}", all[0]);
    }
    for point in ["plan", "work", "check", "verify"] {
        assert!(problems(&[&format!("id = \"e2e\"\nafter = \"{point}\"\nrun = \"true\"\n")]).is_empty(), "{point}");
    }
}

#[test]
fn run_and_agent_are_exclusive() {
    let message = "stage e2e: needs exactly one of run or agent";
    let both = problems(&["id = \"e2e\"\nafter = \"check\"\nrun = \"true\"\nagent = \"scout\"\n"]);
    assert_eq!(both, [message]);
    let neither = problems(&["id = \"e2e\"\nafter = \"check\"\n"]);
    assert_eq!(neither, [message]);
    let unnamed = problems(&["after = \"check\"\n"]);
    assert!(unnamed.iter().any(|p| p.starts_with("stage #")), "{unnamed:?}");
}

#[test]
fn an_unknown_stage_field_lists_the_accepted_ones() {
    let entries = [entry("id = \"e2e\"\nafter = \"check\"\nrun = \"true\"\nretries = 2\n")];
    let all = validate_entries(&entries);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!((all[0].index, all[0].key.as_str(), all[0].accepted.as_str()), (0, "retries", FIELDS));
    assert!(all[0].to_string().contains(FIELDS), "{}", all[0]);
}

fn settings_with(stages: Vec<StageCfg>, defs: &[(&str, serde_json::Value)]) -> Settings {
    let env = ConfigEnv::new();
    let (mut settings, _) = env.load();
    settings.workflow.stage = stages;
    for (name, def) in defs {
        settings.workflow.agent_entries.insert((*name).to_string(), def.clone());
    }
    settings
}

#[test]
fn a_blocking_agent_stage_needs_a_verdict_agent() {
    let message = "stage sec: a blocking agent stage needs an agent that returns a verdict; set gate = \"advise\" or pick a verdict agent";
    let defs = [("builder", json!({"base": "worker"})), ("secrev", json!({"base": "reviewer"}))];
    let agent_stage = |agent: &str, gate: &str| StageCfg {
        id: "sec".into(),
        after: "check".into(),
        agent: Some(agent.into()),
        gate: gate.into(),
        ..StageCfg::default()
    };

    let refused = declared(&settings_with(vec![agent_stage("builder", "block")], &defs)).unwrap_err();
    assert_eq!(refused, [message]);

    let advising = declared(&settings_with(vec![agent_stage("builder", "advise")], &defs)).expect("an advising stage loads");
    assert_eq!(advising.len(), 1);
    assert!(!advising[0].block);

    let verdict = declared(&settings_with(vec![agent_stage("secrev", "block")], &defs)).expect("a verdict agent may block");
    assert!(verdict[0].block);
    assert_eq!(verdict[0].after, Point::Check);
}

#[test]
fn validate_entries_reports_index_key_found_and_accepted() {
    let entries = [
        entry("id = \"one\"\nafter = \"work\"\nrun = \"true\"\n"),
        entry("id = \"two\"\nafter = \"later\"\nrun = \"true\"\n"),
    ];
    let all = validate_entries(&entries);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].index, 1);
    assert_eq!(all[0].key, "after");
    assert_eq!(all[0].found, "later");
    assert_eq!(all[0].accepted, POINTS);
}

type Body<R> = Box<dyn for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send>;

/// Runs `body` once inside the session's turn and keeps its result, or the message of its panic.
struct Scenario<R> {
    body: Mutex<Option<Body<R>>>,
    out: Arc<Mutex<Option<Result<R, String>>>>,
}

impl<R: Send + 'static> Pipeline for Scenario<R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let body = self.body.lock().unwrap().take().expect("one turn");
            let done = AssertUnwindSafe(body(t)).catch_unwind().await.map_err(|p| {
                p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
            });
            *self.out.lock().unwrap() = Some(done);
            Ok(())
        })
    }
}

/// Opens a session whose settings carry `stages` and runs `body` in its turn.
async fn in_turn<R, F>(env: &Env, stages: Vec<StageCfg>, body: F) -> R
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", None);
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let tweak = move |settings: &mut Settings| settings.workflow.stage = stages;
    let opened = kit::open_with(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, tweak, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    done.unwrap_or_else(|message| panic!("{message}"))
}

/// A command that appends a line to `file`, prints `boom` and exits 1.
fn fail_counted(file: &Path) -> String {
    if cfg!(windows) {
        format!("Add-Content -Path '{}' -Value x; Write-Output 'boom'; exit 1", file.display())
    } else {
        format!("echo x >> '{}'; echo boom; exit 1", file.display())
    }
}

/// A command that writes `file` and exits 0.
fn touch(file: &Path) -> String {
    if cfg!(windows) {
        format!("Set-Content -Path '{}' -Value x", file.display())
    } else {
        format!("echo x > '{}'", file.display())
    }
}

#[tokio::test]
async fn sizes_filter_which_stages_run() {
    let env = Env::new();
    let marker = env.root.join("ran.txt");
    let mut big = stage("big", "check", &touch(&marker));
    big.sizes = vec!["large".into()];
    let seen = marker.clone();
    let (skipped, then_ran, large) = in_turn(&env, vec![big], move |t| {
        Box::pin(async move {
            let medium = run_at(t, Point::Check, Size::Medium).await;
            let elsewhere = run_at(t, Point::Work, Size::Large).await;
            let skipped = (medium, elsewhere, seen.exists());
            let large = run_at(t, Point::Check, Size::Large).await;
            (skipped, seen.exists(), large)
        })
    })
    .await;
    assert_eq!(skipped, (StageOutcome::Passed, StageOutcome::Passed, false), "a large-only stage skips medium and other points");
    assert_eq!(large, StageOutcome::Passed);
    assert!(then_ran, "the stage runs for its size at its point");
}

#[tokio::test]
async fn a_failing_blocking_run_retries_then_pauses() {
    let env = Env::new();
    let counter = env.root.join("rounds.txt");
    let e2e = stage("e2e", "check", &fail_counted(&counter));
    let outcome = in_turn(&env, vec![e2e], |t| Box::pin(async move { run_at(t, Point::Check, Size::Large).await })).await;
    let StageOutcome::Blocked { id, tail } = outcome else { panic!("expected Blocked, got {outcome:?}") };
    assert_eq!(id, "e2e");
    assert!(tail.contains("stage e2e failed after 3 rounds"), "{tail}");
    assert!(tail.contains("boom"), "the failing tail is kept: {tail}");
    let rounds = std::fs::read_to_string(&counter).unwrap().lines().count();
    assert_eq!(rounds, 3, "the command ran once per round");
}

#[tokio::test]
async fn an_advising_failure_continues() {
    let env = Env::new();
    let mut lint = stage("lint", "work", "exit 1");
    lint.gate = "advise".into();
    let outcome = in_turn(&env, vec![lint], |t| Box::pin(async move { run_at(t, Point::Work, Size::Medium).await })).await;
    assert_eq!(outcome, StageOutcome::Advised(vec!["stage lint: exit 1".to_string()]));
}

#[tokio::test]
async fn the_tail_is_shaped() {
    let env = Env::new();
    let command = if cfg!(windows) {
        "1..500 | ForEach-Object { Write-Output ('line ' + $_) }; exit 1"
    } else {
        "i=1; while [ $i -le 500 ]; do echo line $i; i=$((i+1)); done; exit 1"
    };
    let mut loud = stage("loud", "check", command);
    loud.max_rounds = 1;
    let outcome = in_turn(&env, vec![loud], |t| Box::pin(async move { run_at(t, Point::Check, Size::Large).await })).await;
    let StageOutcome::Blocked { tail, .. } = outcome else { panic!("expected Blocked, got {outcome:?}") };
    let shown: Vec<&str> = tail.lines().filter(|l| l.starts_with("line ")).collect();
    assert!(!shown.is_empty() && shown.len() <= 40, "{} output lines", shown.len());
    assert!(shown.iter().map(|l| l.chars().count() + 1).sum::<usize>() <= 2000, "{tail}");
    assert!(tail.contains("line 500") && !tail.contains("line 400\n"), "the end of the output is kept: {tail}");
}

#[test]
fn registry_rows_exist_and_are_trusted() {
    let registry = Registry::shared();
    for field in ["id", "after", "run", "agent", "sizes", "gate", "max_rounds", "timeout"] {
        let path = format!("workflow.stage.{field}");
        let key = registry.get(&path).unwrap_or_else(|| panic!("no row {path}"));
        assert!(key.trust, "{path} runs commands, so it is trusted");
    }
}
