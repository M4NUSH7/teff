//! The checkpoint stage: refused without evidence; otherwise commit, tick the plan and keep one fact.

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
use loop_common::{Env, FnHook, finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::facts::FactKind;
use teff_core::hooks::{HookDecision, HookEvent, HookKind, HookReply};
use teff_core::kernel::checkpoint::{missing_evidence, run as checkpoint_run};
use teff_core::kernel::evidence::{EvidenceRow, record};
use teff_core::kernel::plan_file;
use teff_core::kernel::types::{CheckpointRecord, Finding, KernelState, Milestone, RevertOutcome, Severity, Size, VerifyOutcome};
use teff_core::models::Models;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;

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

/// Opens a session over the project in `env` with the project `workflow` settings and runs `body` in its turn.
async fn in_turn<R, F>(env: &Env, workflow: Value, hooks: Vec<Arc<FnHook>>, body: F) -> R
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let models: Arc<dyn Models> = kit::Fleet::single(ScriptedProvider::new(vec![]));
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        for hook in hooks {
            b.hook(hook);
        }
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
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

/// A repository with one commit, and the milestone's new file in the working tree.
fn repo_with_work(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("initial.txt"), "initial\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: initial"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/search.rs"), "fn search() {}\n").unwrap();
}

fn per_task() -> Value {
    json!({"git": {"commit": "per_task", "push": "never", "dirty_tree": "continue"}})
}

fn milestone(commands: &[&str]) -> Milestone {
    Milestone {
        id: "M1".into(),
        title: "add search".into(),
        goal: "add search".into(),
        write_set: vec!["src/search.rs".into()],
        commands: commands.iter().map(|c| c.to_string()).collect(),
        done: false,
    }
}

fn row(milestone: &str, command: &str, exit_code: Option<i32>, at: i64) -> EvidenceRow {
    EvidenceRow::from_output("s1", 1, Some(milestone), command, exit_code, b"ok\n", 65_536, None, at, at + 1)
}

fn minor() -> Finding {
    Finding {
        severity: Severity::Minor,
        file: "src/search.rs".into(),
        line: 1,
        claim: "a name is unclear".into(),
        evidence: "fn search".into(),
    }
}

/// What one run of the checkpoint stage did.
struct Ran {
    result: Result<CheckpointRecord, String>,
    plan_before: String,
    plan_after: String,
    ids: Vec<String>,
    /// The `checkpoint` part of every turn fact that has one.
    facts: Vec<Value>,
}

/// Writes the plan, records one passing row per `passes` command, and runs the stage for the milestone at index `index`.
async fn staged(env: &Env, workflow: Value, hooks: Vec<Arc<FnHook>>, m: Milestone, passes: &[&str], revert: RevertOutcome, index: u32) -> Ran {
    let (root, passes) = (env.root.clone(), passes.iter().map(|c| c.to_string()).collect::<Vec<_>>());
    in_turn(env, workflow, hooks, move |t| {
        Box::pin(async move {
            let session = t.session().0.clone();
            let plan = plan_file::write(&root, &session, std::slice::from_ref(&m)).unwrap();
            let plan_before = std::fs::read_to_string(&plan).unwrap();
            let mut ids = Vec::new();
            for (n, command) in passes.iter().enumerate() {
                let passing = EvidenceRow::from_output(&session, t.number(), Some(&m.id), command, Some(0), b"ok\n", 65_536, None, 10 + n as i64, 11 + n as i64);
                ids.push(record(t.db(), &passing).unwrap());
            }
            let mut st = KernelState::new(&session, Size::Large);
            st.milestone = index;
            let verify = VerifyOutcome::Approved { minor: vec![minor()] };
            let result = checkpoint_run(t, &st, &m, &plan, revert, &verify).await;
            let plan_after = std::fs::read_to_string(&plan).unwrap();
            let stored = t.facts().for_turn(t.session(), t.number()).unwrap();
            let facts = stored
                .into_iter()
                .filter(|f| f.fact.kind == FactKind::Turn)
                .filter_map(|f| f.fact.detail.and_then(|d| d.get("checkpoint").cloned()))
                .collect();
            Ran { result, plan_before, plan_after, ids, facts }
        })
    })
    .await
}

#[test]
fn missing_evidence_lists_commands_without_a_pass() {
    let rows = [row("M1", "a", Some(0), 1), row("M1", "b", Some(1), 2)];
    assert_eq!(missing_evidence(&rows, &milestone(&["a", "b"])), ["b"]);
    let elsewhere = [row("M2", "x", Some(0), 1), row("M1", "y", None, 2)];
    assert_eq!(missing_evidence(&elsewhere, &milestone(&["x", "y"])), ["x", "y"], "another milestone's row and a row without an exit code do not count");
}

#[test]
fn latest_row_decides() {
    let fixed = [row("M1", "b", Some(1), 1), row("M1", "b", Some(0), 2)];
    assert!(missing_evidence(&fixed, &milestone(&["b"])).is_empty());
    let broken = [row("M1", "b", Some(0), 1), row("M1", "b", Some(1), 2)];
    assert_eq!(missing_evidence(&broken, &milestone(&["b"])), ["b"]);
}

#[tokio::test]
async fn refused_without_evidence() {
    let env = Env::new();
    repo_with_work(&env.root);
    let head = git(&env.root, &["rev-parse", "HEAD"]);
    let ran = staged(&env, per_task(), vec![], milestone(&["a"]), &[], RevertOutcome::Failing, 0).await;
    let error = ran.result.expect_err("no evidence, no checkpoint");
    assert!(error.contains("no passing evidence for a"), "{error}");
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), head, "no commit");
    assert_eq!(ran.plan_after, ran.plan_before, "the plan is unchanged");
}

#[tokio::test]
async fn refused_when_new_test_passes_without_change() {
    let env = Env::new();
    repo_with_work(&env.root);
    let head = git(&env.root, &["rev-parse", "HEAD"]);
    let revert = RevertOutcome::NotFailing { files: vec!["tests/new_test.rs".into()] };
    let ran = staged(&env, per_task(), vec![], milestone(&["a"]), &["a"], revert, 0).await;
    let error = ran.result.expect_err("a test that passes without the change is not evidence");
    assert!(error.contains("tests/new_test.rs"), "{error}");
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), head, "no commit");
    assert_eq!(ran.plan_after, ran.plan_before, "the plan is unchanged");
}

#[tokio::test]
async fn skipped_revert_continues_with_note() {
    let env = Env::new();
    repo_with_work(&env.root);
    let revert = RevertOutcome::Skipped("not a git repository".into());
    let ran = staged(&env, per_task(), vec![], milestone(&["a"]), &["a"], revert, 0).await;
    let record = ran.result.expect("a skipped revert run does not refuse");
    assert!(record.note.contains("not a git repository"), "{}", record.note);
}

#[tokio::test]
async fn no_commands_declared_continues_with_note() {
    let env = Env::new();
    repo_with_work(&env.root);
    let ran = staged(&env, per_task(), vec![], milestone(&[]), &[], RevertOutcome::Failing, 0).await;
    let record = ran.result.expect("no commands, nothing to refuse");
    assert!(record.note.contains("no check commands declared"), "{}", record.note);
}

#[tokio::test]
async fn checkpoint_commits_and_ticks() {
    let env = Env::new();
    repo_with_work(&env.root);
    let before = git(&env.root, &["rev-parse", "HEAD"]);
    let ran = staged(&env, per_task(), vec![], milestone(&["a"]), &["a"], RevertOutcome::Failing, 0).await;
    let record = ran.result.expect("the checkpoint is accepted");
    let head = git(&env.root, &["rev-parse", "HEAD"]);
    assert_ne!(head, before, "a commit was made");
    assert_eq!(record.commit, Some(head.clone()), "the record holds the new HEAD");
    assert_eq!(git(&env.root, &["show", "--name-only", "--format=", "HEAD"]), "src/search.rs");
    assert!(ran.plan_before.contains("- [ ] M1 add search"), "{}", ran.plan_before);
    assert!(ran.plan_after.contains("- [x] M1 add search"), "{}", ran.plan_after);
    assert_eq!(ran.plan_after, ran.plan_before.replacen("[ ]", "[x]", 1), "the tick is the only change");
}

#[tokio::test]
async fn git_disabled_gives_no_commit() {
    let env = Env::new();
    repo_with_work(&env.root);
    let before = git(&env.root, &["rev-parse", "HEAD"]);
    let ran = staged(&env, json!({"git": {"enabled": false}}), vec![], milestone(&["a"]), &["a"], RevertOutcome::Failing, 0).await;
    let record = ran.result.expect("the checkpoint is accepted without a commit");
    assert_eq!(record.commit, None);
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), before, "nothing was committed");
    assert!(ran.plan_after.contains("- [x] M1 add search"), "the plan is still ticked: {}", ran.plan_after);
}

#[tokio::test]
async fn checkpoint_fact_is_recorded() {
    let env = Env::new();
    repo_with_work(&env.root);
    let ran = staged(&env, per_task(), vec![], milestone(&["a"]), &["a"], RevertOutcome::Failing, 2).await;
    let record = ran.result.expect("the checkpoint is accepted");
    assert_eq!(record.milestone, 2);
    assert_eq!(record.evidence_ids, ran.ids);
    assert_eq!(record.minor, [minor()]);
    assert_eq!(ran.facts.len(), 1, "{:?}", ran.facts);
    let fact = &ran.facts[0];
    assert_eq!(fact["milestone"], json!(record.milestone));
    assert_eq!(fact["commit"], json!(record.commit));
    assert_eq!(fact["evidence_ids"], json!(record.evidence_ids));
    assert_eq!(fact["minor"].as_array().map(Vec::len), Some(1));
    assert!(fact.get("rejected").is_some() && fact.get("note").is_some(), "{fact}");
}

#[tokio::test]
async fn commit_goes_through_pre_git_hook() {
    let env = Env::new();
    repo_with_work(&env.root);
    let before = git(&env.root, &["rev-parse", "HEAD"]);
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let deny = FnHook::new("deny-commit", &[HookKind::PreGit], move |ev| match ev {
        HookEvent::PreGit { action, .. } => {
            log.lock().unwrap().push(action.clone());
            if action == "commit" {
                HookReply { decision: Some(HookDecision::Deny), reason: Some("no commits in this test".into()), ..Default::default() }
            } else {
                HookReply::default()
            }
        }
        _ => HookReply::default(),
    });
    let ran = staged(&env, per_task(), vec![deny], milestone(&["a"]), &["a"], RevertOutcome::Failing, 0).await;
    let error = ran.result.expect_err("the hook denied the commit");
    assert!(error.contains("no commits in this test"), "{error}");
    assert!(seen.lock().unwrap().iter().any(|a| a == "commit"), "{:?}", seen.lock().unwrap());
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), before, "no commit");
    assert_eq!(ran.plan_after, ran.plan_before, "the plan is unticked");
}
