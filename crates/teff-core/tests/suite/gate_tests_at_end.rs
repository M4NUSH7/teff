//! The review gate runs the test command once after a plan's last task, scoped to the affected
//! packages (19/09 behaviour 1-3).
use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use teff_core::config::propose_checks;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::GateBridge;
use teff_core::gate::affected::{Affected, affected_packages, scoped_test_command};
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateResult};

/// Plans the tasks, then reviews them in order and keeps every result.
struct Run {
    tasks: Vec<TaskPlan>,
    out: Arc<Mutex<Vec<GateResult>>>,
}
impl Pipeline for Run {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let plan = Plan { decisions: Vec::new(), understanding: prompt.clone(), tasks: self.tasks.clone() };
            gate.plan(t, &prompt, &plan, Attempt::default()).await;
            for task in &self.tasks {
                let result = gate.review(t, task, Attempt::default()).await;
                self.out.lock().unwrap().push(result);
            }
            Ok(())
        })
    }
}

fn task(id: &str) -> TaskPlan {
    TaskPlan {
        id: id.into(),
        title: "component".into(),
        steps: vec!["update a component".into()],
        write_set: vec!["a.txt".into()],
        requirements: vec!["a component".into()],
        files: vec!["a.txt".into()],
        est_lines: 20,
        ..Default::default()
    }
}

fn configure(env: &Env, checks: Value) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[local]\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
    std::fs::write(env.home().join("workflow.json"), json!({"checks": checks, "review": {"diff_check": "off"}}).to_string()).unwrap();
}

async fn review_all(env: &Env, tasks: Vec<TaskPlan>) -> Vec<GateResult> {
    let out = Arc::new(Mutex::new(vec![]));
    let got = out.clone();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root, ScriptedProvider::new(vec![]), Approvals::DenyAll,
        move |b| { b.pipeline(Arc::new(Run { tasks, out: got })); },
    );
    started(&mut front).await;
    run_turn(&mut front, "component").await;
    finish(front, handle).await;
    out.lock().unwrap().clone()
}

/// How many times the test command ran: each run appends one `Q` to `ran.log`.
fn runs(env: &Env) -> usize {
    std::fs::read(env.root.join("ran.log")).map(|b| b.iter().filter(|c| **c == b'Q').count()).unwrap_or(0)
}

fn no_checks(r: &GateResult) -> bool {
    r.notes.iter().any(|n| n == teff_gate::checks::NO_CHECKS)
}

#[tokio::test]
async fn the_test_command_runs_once_after_the_last_task_only() {
    let env = Env::new();
    configure(&env, json!({"test": "echo Q >> ran.log"}));
    let results = review_all(&env, vec![task("T1"), task("T2"), task("T3")]).await;
    assert_eq!(results.len(), 3);
    assert_eq!(runs(&env), 1, "one run for a three-task plan, after the last review");
}

#[tokio::test]
async fn test_at_end_off_never_runs_and_full_runs() {
    for (mode, expected) in [("off", 0), ("full", 1), ("affected", 1)] {
        let env = Env::new();
        configure(&env, json!({"test": "echo Q >> ran.log", "test_at_end": mode}));
        review_all(&env, vec![task("T1")]).await;
        assert_eq!(runs(&env), expected, "test_at_end = {mode}");
    }
}

#[tokio::test]
async fn a_red_test_run_fails_the_review_with_the_error_and_the_tail() {
    let env = Env::new();
    configure(&env, json!({"test": "echo \"error: first target failed\"; echo \"FAILED target_two\"; exit 1"}));
    let results = review_all(&env, vec![task("T1")]).await;
    let r = &results[0];
    assert_ne!(r.verdict, teff_gate::GateVerdict::Yes, "a red test run does not pass the review");
    let detail: String = r.hard.iter().filter(|c| !c.passed).map(|c| format!("{} {}", c.name, c.detail)).collect();
    assert!(detail.contains("first target failed"), "{detail}");
    assert!(detail.contains("target_two"), "the tail names the later failing target: {detail}");
}

#[tokio::test]
async fn the_no_checks_note_goes_only_when_a_check_ran() {
    // A test command that did not run (not the last task) leaves the note in place.
    let env = Env::new();
    configure(&env, json!({"test": "echo Q >> ran.log"}));
    let results = review_all(&env, vec![task("T1"), task("T2")]).await;
    assert!(no_checks(&results[0]), "the first review ran no check: {:?}", results[0].notes);
    assert_eq!(runs(&env), 1);
    // With the run done in the same review the note is not there.
    let env = Env::new();
    configure(&env, json!({"test": "echo Q >> ran.log"}));
    let results = review_all(&env, vec![task("T1")]).await;
    assert!(!no_checks(&results[0]), "the test run counts as a check: {:?}", results[0].notes);
    // Off: nothing ran, so the note stays.
    let env = Env::new();
    configure(&env, json!({"test": "echo Q >> ran.log", "test_at_end": "off"}));
    let results = review_all(&env, vec![task("T1")]).await;
    assert!(no_checks(&results[0]), "test_at_end=off ran nothing: {:?}", results[0].notes);
}

fn package(root: &Path, dir: &str, name: &str, deps: &[&str]) {
    let folder = root.join(dir);
    std::fs::create_dir_all(folder.join("src")).unwrap();
    let deps: String = deps.iter().map(|d| format!("{d} = {{ path = \"../{d}\" }}\n")).collect();
    std::fs::write(folder.join("Cargo.toml"), format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{deps}")).unwrap();
    std::fs::write(folder.join("src/lib.rs"), "").unwrap();
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), "base_pkg", "base_pkg", &[]);
    package(dir.path(), "app_pkg", "app_pkg", &["base_pkg"]);
    package(dir.path(), "lone_pkg", "lone_pkg", &[]);
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers = [\"base_pkg\", \"app_pkg\", \"lone_pkg\"]\n").unwrap();
    dir
}

#[test]
fn affected_packages_are_the_owners_and_their_dependents() {
    let dir = workspace();
    let got = affected_packages(dir.path(), &["base_pkg/src/lib.rs".into()]);
    assert_eq!(got, Affected { packages: vec!["app_pkg".into(), "base_pkg".into()], whole: false });
    let got = affected_packages(dir.path(), &["lone_pkg/src/lib.rs".into()]);
    assert_eq!(got.packages, ["lone_pkg"]);
    let absolute = dir.path().join("app_pkg/src/lib.rs").to_string_lossy().into_owned();
    assert_eq!(affected_packages(dir.path(), &[absolute]).packages, ["app_pkg"]);
}

#[test]
fn crates_outside_the_workspace_members_are_never_targets() {
    let dir = tempfile::tempdir().unwrap();
    package(dir.path(), "crates/base_pkg", "base_pkg", &[]);
    package(dir.path(), "crates/app_pkg", "app_pkg", &["base_pkg"]);
    package(dir.path(), "crates/skipped", "skipped", &["base_pkg"]);
    package(dir.path(), "tests/fixtures/sample", "sample", &["base_pkg"]);
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/skipped\"]\n").unwrap();
    let got = affected_packages(dir.path(), &["crates/base_pkg/src/lib.rs".into()]);
    assert_eq!(got.packages, ["app_pkg", "base_pkg"], "excluded and non-member crates stay out of the reverse pass");
    let got = affected_packages(dir.path(), &["tests/fixtures/sample/src/lib.rs".into(), "crates/skipped/src/lib.rs".into()]);
    assert!(got.packages.is_empty(), "{got:?}");
}

#[test]
fn a_lockfile_or_workspace_manifest_change_is_the_whole_workspace() {
    let dir = workspace();
    for file in ["Cargo.lock", "Cargo.toml"] {
        assert!(affected_packages(dir.path(), &[file.into()]).whole, "{file}");
    }
    assert!(!affected_packages(dir.path(), &["lone_pkg/Cargo.toml".into()]).whole);
}

#[test]
fn scoped_command_adds_packages_and_no_fail_fast() {
    let some = Affected { packages: vec!["a".into(), "b".into()], whole: false };
    assert_eq!(scoped_test_command("cargo test", &some, true), "cargo test -p a -p b --no-fail-fast");
    assert_eq!(scoped_test_command("cargo test --lib", &some, true), "cargo test -p a -p b --no-fail-fast --lib");
    assert_eq!(scoped_test_command("cargo test --no-fail-fast", &some, true), "cargo test -p a -p b --no-fail-fast");
    assert_eq!(scoped_test_command("cargo test", &some, false), "cargo test --no-fail-fast");
    let whole = Affected { packages: vec!["a".into()], whole: true };
    assert_eq!(scoped_test_command("cargo test", &whole, true), "cargo test --no-fail-fast");
    assert_eq!(scoped_test_command("npm run test", &some, true), "npm run test");
    assert_eq!(scoped_test_command("cargo testx", &some, true), "cargo testx");
}

#[tokio::test]
async fn the_gate_runs_the_scoped_cargo_command_for_the_changed_packages() {
    let env = Env::new();
    configure(&env, json!({"test": "cargo test"}));
    let dir = workspace();
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        let to = env.root.join(entry.file_name());
        if entry.path().is_dir() {
            std::fs::create_dir_all(to.join("src")).unwrap();
            std::fs::copy(entry.path().join("Cargo.toml"), to.join("Cargo.toml")).unwrap();
            std::fs::copy(entry.path().join("src/lib.rs"), to.join("src/lib.rs")).unwrap();
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
    let mut last = task("T1");
    last.write_set = vec!["base_pkg/src/lib.rs".into()];
    last.commands = vec!["echo generate".into()];
    review_all(&env, vec![last]).await;
    let db = env.db();
    db.flush().unwrap();
    let evidence: String = db
        .read(|c| Ok(c.query_row("SELECT evidence FROM gate_decisions WHERE phase='review' AND task_id='T1'", [], |r| r.get(0))?))
        .unwrap();
    let evidence: Value = serde_json::from_str(&evidence).unwrap();
    let commands: Vec<&str> = evidence["verification"].as_array().unwrap().iter().filter_map(|v| v["command"].as_str()).collect();
    assert_eq!(commands, ["cargo test -p app_pkg -p base_pkg --no-fail-fast"]);
}

#[test]
fn a_cargo_project_is_proposed_the_no_fail_fast_test_command() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    assert_eq!(propose_checks(dir.path()).test.as_deref(), Some("cargo test --no-fail-fast"));
    assert_eq!(propose_checks(dir.path()).test_at_end, "affected");
}

#[tokio::test]
async fn an_existing_user_test_command_is_used_as_written() {
    let env = Env::new();
    std::fs::write(env.root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    configure(&env, json!({"test": "echo Q >> ran.log"}));
    review_all(&env, vec![task("T1")]).await;
    assert_eq!(runs(&env), 1, "the configured command ran, not the proposal");
}
