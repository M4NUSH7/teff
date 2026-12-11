//! Fixes of the 42-W4 review: a renamed file's finding, a git error while listing added tests, a verify round a git failure must not use up.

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
use teff_core::kernel::revert::try_added_tests_for;
use teff_core::kernel::types::{Finding, KernelState, Milestone, PauseReason, Severity, Size, VerifyOutcome};
use teff_core::kernel::verify::run as verify_run;
use teff_core::models::Models;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};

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
async fn in_turn<R, F>(env: &Env, models: Arc<dyn Models>, body: F) -> R
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(json!({})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let _ = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let done = out.lock().unwrap().take().expect("the body ran");
    match done {
        Ok(result) => result,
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

/// A repository with one commit holding `src/lib.rs`, `src/old.rs` and `lib.txt`; returns that commit.
fn repo(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, "src/lib.rs", "fn a() {}\n");
    write(root, "src/old.rs", "fn one() {}\nfn two() {}\nfn three() {}\nfn four() {}\nfn five() {}\nfn six() {}\nfn seven() {}\nfn eight() {}\n");
    write(root, "lib.txt", "nothing\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    git(root, &["rev-parse", "HEAD"])
}

fn milestone(id: &str) -> Milestone {
    Milestone { id: id.into(), title: "change a".into(), goal: "change a".into(), write_set: vec!["src/lib.rs".into()], commands: vec![], done: false }
}

fn blocker(file: &str, line: u32, claim: &str) -> Finding {
    Finding { severity: Severity::Blocker, file: file.into(), line, claim: claim.into(), evidence: format!("evidence for {claim}") }
}

fn reply_json(approved: bool, findings: &[Value]) -> String {
    json!({"approved": approved, "findings": findings}).to_string()
}

fn finding_json(f: &Finding) -> Value {
    json!({"severity": f.severity.as_str(), "file": f.file, "line": f.line, "claim": f.claim, "evidence": f.evidence})
}

const MISSING: &str = "0123456789abcdef0123456789abcdef01234567";

// ---------------------------------------------------------------------------------------
// Behaviour 1: a finding on a renamed file stays open while the file is still changed.

#[tokio::test]
async fn renamed_file_finding_stays_open() {
    let env = Env::new();
    let base = repo(&env.root);
    git(&env.root, &["mv", "src/old.rs", "src/new.rs"]);
    write(&env.root, "src/new.rs", "fn one() {}\nfn two() {}\nfn three() {}\nfn four() { 4; }\nfn five() {}\nfn six() {}\nfn seven() {}\nfn eight() {}\n");
    let root = env.root.clone();
    let found = blocker("src/new.rs", 4, "the body is wrong");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(false, &[finding_json(&found)])), text_reply(&reply_json(true, &[]))]);
    let (first, second) = in_turn(&env, kit::Fleet::single(script.clone()), move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let m = milestone("M1");
            let first = verify_run(t, &mut st, &m, &base, "no check").await;
            write(&root, "src/lib.rs", "fn a() { 1; }\n");
            let second = verify_run(t, &mut st, &m, &base, "no check").await;
            (first, second)
        })
    })
    .await;
    assert_eq!(first, VerifyOutcome::Findings(vec![found.clone()]));
    assert_eq!(second, VerifyOutcome::Findings(vec![found]), "the renamed file is still changed, its blocker stays");
}

// ---------------------------------------------------------------------------------------
// Behaviour 2: a git error while listing added tests is reported.

#[tokio::test]
async fn added_tests_for_reports_a_git_error() {
    let env = Env::new();
    repo(&env.root);
    let got = try_added_tests_for(&env.root, MISSING, "s1").await;
    let Err(why) = got else { panic!("expected Err, got {got:?}") };
    assert!(why.starts_with("git status failed: "), "{why}");
}

// ---------------------------------------------------------------------------------------
// Behaviour 3: a git failure pause does not use up a verify round.

#[tokio::test]
async fn git_failure_does_not_use_a_verify_round() {
    let env = Env::new();
    repo(&env.root);
    let script = ScriptedProvider::new(vec![]);
    let (first, second, round) = in_turn(&env, kit::Fleet::single(script), move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let m = milestone("M1");
            let first = verify_run(t, &mut st, &m, MISSING, "no check").await;
            let second = verify_run(t, &mut st, &m, MISSING, "no check").await;
            (first, second, st.verify_round)
        })
    })
    .await;
    assert_eq!(first, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] });
    assert_eq!(second, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] });
    assert_eq!(round, 0, "a git failure is not a verify round");
}
