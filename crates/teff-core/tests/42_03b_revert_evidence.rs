//! The revert run: a test added with its code must fail on the milestone's base commit.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::evidence::rows_for;
use teff_core::kernel::revert::{added_tests, run as revert_run};
use teff_core::kernel::types::{KernelState, Milestone, RevertOutcome, Size};
use teff_core::models::Models;
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_store::TeffHome;
use teff_store::evidence::rows_of;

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

/// Opens a session over the project in `env` and runs `body` in its turn.
async fn in_turn<R, F>(env: &Env, workflow: Value, body: F) -> (R, Vec<Event>)
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    match done {
        Ok(result) => (result, events),
        Err(message) => panic!("{message}"),
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A repository whose one commit holds `lib.txt` (no `def f`) and `files`; returns that commit.
fn repo(root: &Path, files: &[(&str, &str)]) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, "lib.txt", "nothing\n");
    for (path, text) in files {
        write(root, path, text);
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    git(root, &["rev-parse", "HEAD"])
}

/// Passes when the one line of `tests/new_test.txt` is a line of `lib.txt`; a missing test file is not a pass.
fn test_command() -> String {
    if cfg!(windows) {
        "$p = Get-Content tests/new_test.txt; if ((Get-Content lib.txt) -contains $p) { exit 0 } else { exit 1 }".to_string()
    } else {
        "grep -qxFf tests/new_test.txt lib.txt".to_string()
    }
}

/// A command with no `test` in its text.
fn build_command() -> String {
    if cfg!(windows) { "[Console]::Out.Write(\"build`n\")".to_string() } else { "printf 'build\\n'".to_string() }
}

fn milestone(commands: Vec<String>) -> Milestone {
    Milestone {
        id: "M1".into(),
        title: "add f".into(),
        goal: "add f".into(),
        write_set: vec!["lib.txt".into(), "tests/new_test.txt".into()],
        commands,
        done: false,
    }
}

/// The milestone's work on top of the base: `lib.txt` gains `def f` and a new test file holds `new_test`.
fn work(root: &Path, new_test: &str) {
    write(root, "lib.txt", "nothing\ndef f\n");
    write(root, "tests/new_test.txt", new_test);
}

#[tokio::test]
async fn added_tests_picks_test_paths_only() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    for path in ["src/a.rs", "tests/b.rs", "web/c.spec.ts", "test_d.py", "e_test.go"] {
        write(&env.root, path, "x\n");
    }
    let mut found = added_tests(&env.root, &base).await;
    found.sort();
    assert_eq!(found, ["e_test.go", "test_d.py", "tests/b.rs", "web/c.spec.ts"]);
}

#[tokio::test]
async fn added_tests_ignores_modified_files() {
    let env = Env::new();
    let base = repo(&env.root, &[("tests/b.rs", "one\n")]);
    write(&env.root, "tests/b.rs", "two\n");
    assert!(added_tests(&env.root, &base).await.is_empty(), "a modified test is not an added one");
    write(&env.root, "tests/new.rs", "x\n");
    assert_eq!(added_tests(&env.root, &base).await, ["tests/new.rs"]);
}

#[tokio::test]
async fn no_added_tests_is_skipped() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    let commands = vec![test_command()];
    let ((outcome, all), _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone(commands), &base, &[]).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    assert!(matches!(outcome, RevertOutcome::Skipped(_)), "{outcome:?}");
    assert!(all.is_empty(), "no row for a skipped run: {all:?}");
}

#[tokio::test]
async fn non_git_project_is_skipped() {
    let env = Env::new();
    let commands = vec![test_command()];
    let tests = vec!["tests/new_test.txt".to_string()];
    let ((outcome, all), _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone(commands), "0000000000000000000000000000000000000000", &tests).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    match outcome {
        RevertOutcome::Skipped(reason) => assert!(reason.contains("not a git repository"), "{reason}"),
        other => panic!("expected Skipped, got {other:?}"),
    }
    assert!(all.is_empty(), "{all:?}");
}

#[tokio::test]
async fn new_test_failing_on_base_is_failing() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    work(&env.root, "def f\n");
    let commands = vec![build_command(), test_command()];
    let asked = commands[1].clone();
    let tests = vec!["tests/new_test.txt".to_string()];
    let ((outcome, found), _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone(commands), &base, &tests).await;
            (outcome, rows_for(t.db(), &st.session, "M1#revert").unwrap())
        })
    })
    .await;
    assert_eq!(outcome, RevertOutcome::Failing);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].command, asked, "the first command with `test` in it runs");
    assert!(found[0].exit_code.is_some_and(|code| code != 0), "{:?}", found[0].exit_code);
    assert_eq!(found[0].commit, None);
}

#[tokio::test]
async fn new_test_passing_on_base_is_not_failing() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    work(&env.root, "nothing\n");
    let commands = vec![build_command(), test_command()];
    let tests = vec!["tests/new_test.txt".to_string()];
    let ((outcome, found), _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone(commands), &base, &tests).await;
            (outcome, rows_for(t.db(), &st.session, "M1#revert").unwrap())
        })
    })
    .await;
    assert_eq!(outcome, RevertOutcome::NotFailing { files: vec!["tests/new_test.txt".to_string()] });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].exit_code, Some(0), "the copied test file was found on the base");
}

#[tokio::test]
async fn worktree_is_removed_after_run() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    work(&env.root, "def f\n");
    let commands = vec![test_command()];
    let tests = vec!["tests/new_test.txt".to_string()];
    let (outcome, _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            revert_run(t, &st, &milestone(commands), &base, &tests).await
        })
    })
    .await;
    assert_eq!(outcome, RevertOutcome::Failing, "the run really used a worktree");
    let revert = TeffHome::at(env.home()).cache().join("revert");
    let left = std::fs::read_dir(&revert).map(|dir| dir.count()).unwrap_or(0);
    assert_eq!(left, 0, "{} still holds entries", revert.display());
    let listed = git(&env.root, &["worktree", "list", "--porcelain"]);
    assert_eq!(listed.lines().filter(|l| l.starts_with("worktree ")).count(), 1, "{listed}");
}

#[tokio::test]
async fn working_tree_is_untouched() {
    let env = Env::new();
    let base = repo(&env.root, &[]);
    work(&env.root, "def f\n");
    let read = |root: &Path| (std::fs::read(root.join("lib.txt")).unwrap(), std::fs::read(root.join("tests/new_test.txt")).unwrap());
    let before = (read(&env.root), git(&env.root, &["rev-parse", "HEAD"]));
    let commands = vec![test_command()];
    let tests = vec!["tests/new_test.txt".to_string()];
    let (outcome, _) = in_turn(&env, json!({}), move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            revert_run(t, &st, &milestone(commands), &base, &tests).await
        })
    })
    .await;
    assert_eq!(outcome, RevertOutcome::Failing, "the run really happened");
    assert_eq!(read(&env.root).0, b"nothing\ndef f\n");
    let after = (read(&env.root), git(&env.root, &["rev-parse", "HEAD"]));
    assert_eq!(before.0, after.0, "the milestone's files have the same bytes");
    assert_eq!(before.1, after.1, "no commit was made");
}
