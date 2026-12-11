//! Review fixes of 42-W2: untracked files, verify rounds, evidence commands, revert exit codes, checkpoint ticks, budget pauses, brief rows.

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
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{CallGuard, EngineError, Pipeline, Turn, TurnIo};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::kernel::check::run as check_run;
use teff_core::kernel::checkpoint::{missing_evidence, run as checkpoint_run};
use teff_core::kernel::evidence::{EvidenceRow, rows_for};
use teff_core::kernel::milestone::{start_in, work};
use teff_core::kernel::plan_file;
use teff_core::kernel::revert::{added_tests, added_tests_for, run as revert_run};
use teff_core::kernel::types::{CheckOutcome, Finding, KernelState, Milestone, PauseReason, RevertOutcome, Severity, Size, VerifyOutcome};
use teff_core::kernel::verify::{load_untracked, run as verify_run, save_untracked};
use teff_core::lifecycle::budget::{self, BudgetGuard};
use teff_core::lifecycle::{Cut, rebuild_history};
use teff_core::models::{Models, Picked};
use teff_core::protocol::{Event, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::Db;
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

/// Opens a session over the project in `env` and runs `body` in its turn; the events of the turn come back too.
async fn in_turn<R, F>(env: &Env, workflow: Value, models: Arc<dyn Models>, hooks: Vec<Arc<FnHook>>, body: F) -> (R, Vec<Event>)
where
    R: Send + 'static,
    F: for<'a, 'b> FnOnce(&'a mut Turn<'b>) -> BoxFuture<'a, R> + Send + 'static,
{
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Scenario { body: Mutex::new(Some(Box::new(body))), out: out.clone() });
    let opened = kit::open(&env.home(), &env.root, models, kit::direct_ask(), Approvals::DenyAll, move |b| {
        for hook in hooks {
            b.hook(hook);
        }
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

fn no_model() -> Arc<dyn Models> {
    kit::Fleet::single(ScriptedProvider::new(vec![]))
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

/// A repository with one commit holding `src/lib.rs` and `lib.txt`; returns that commit.
fn repo(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    write(root, "src/lib.rs", "fn a() {}\n");
    write(root, "lib.txt", "nothing\n");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    git(root, &["rev-parse", "HEAD"])
}

fn milestone(id: &str, commands: &[String]) -> Milestone {
    Milestone {
        id: id.into(),
        title: "change a".into(),
        goal: "change a".into(),
        write_set: vec!["src/lib.rs".into()],
        commands: commands.to_vec(),
        done: false,
    }
}

/// A command that prints `text` and a newline, then exits with `code`.
fn say(text: &str, code: i32) -> String {
    if cfg!(windows) {
        format!("[Console]::Out.Write(\"{text}`n\"); exit {code}")
    } else {
        format!("printf '{text}\\n'; exit {code}")
    }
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

fn status_notes(events: &[Event], key: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::StatusNote { key: k, text } if k == key => Some(text.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Behaviour 1: untracked files that were there before the milestone are not its work.

#[tokio::test]
async fn work_saves_the_untracked_list_once_per_milestone() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "tests/old_test.txt", "before\n");
    let root = env.root.clone();
    let script = ScriptedProvider::new(vec![text_reply("done"), text_reply("again")]);
    let ((first, second, added, plain), _) = in_turn(&env, json!({"kernel": {"enabled": true}}), kit::Fleet::single(script), vec![], move |t| {
        Box::pin(async move {
            let session = t.session().0.clone();
            let mut st = KernelState::new(&session, Size::Small);
            let m = milestone("M1", &[]);
            work(t, &mut st, &m, None).await.unwrap();
            let first = load_untracked(&root, &session);
            write(&root, "tests/new_test.txt", "after\n");
            work(t, &mut st, &m, Some("fix it")).await.unwrap();
            let second = load_untracked(&root, &session);
            let mut added = added_tests_for(&root, &base, &session).await;
            added.sort();
            let mut plain = added_tests(&root, &base).await;
            plain.sort();
            (first, second, added, plain)
        })
    })
    .await;
    let first = first.expect("the list is saved before the writer runs");
    assert!(first.contains(&"tests/old_test.txt".to_string()), "{first:?}");
    assert!(!first.contains(&"tests/new_test.txt".to_string()), "{first:?}");
    assert_eq!(second, Some(first), "a feedback round does not replace the list");
    assert_eq!(added, ["tests/new_test.txt"], "the file that was already there is not an added test");
    assert_eq!(plain, ["tests/new_test.txt", "tests/old_test.txt"], "with no session the list is not read");
}

#[tokio::test]
async fn verify_leaves_out_files_that_were_untracked_before() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "notes.txt", "pre-existing scratch\n");
    write(&env.root, "src/new_module.rs", "fn new_module() {}\n");
    let root = env.root.clone();
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let (outcome, _) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let session = t.session().0.clone();
            save_untracked(&root, &session, &["notes.txt".to_string()]).unwrap();
            let mut st = KernelState::new(&session, Size::Large);
            verify_run(t, &mut st, &milestone("M1", &[]), &base, "no check").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Approved { minor: vec![] });
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "the new file is reviewed");
    let sent = kit::request_text(&requests[0]);
    assert!(!sent.contains("notes.txt"), "the old untracked file is not part of the review: {sent}");
}

// ---------------------------------------------------------------------------------------
// Behaviour 2: a new file is reviewed whole; a git error is a pause.

#[tokio::test]
async fn verify_reviews_an_untracked_file_whole() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/new_module.rs", "fn new_module() {}\nfn second() {}\n");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let (outcome, _) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone("M1", &[]), &base, "no check").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Approved { minor: vec![] });
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "an unstaged new file is not an empty diff");
    let sent = kit::request_text(&requests[0]);
    assert!(sent.contains("+++ b/src/new_module.rs"), "{sent}");
    assert!(sent.contains("+fn new_module() {}") && sent.contains("+fn second() {}"), "{sent}");
}

#[tokio::test]
async fn verify_cuts_a_big_untracked_file() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/big.rs", &format!("{}\n", "a".repeat(70 * 1024)));
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone("M1", &[]), &base, "no check").await
        })
    })
    .await;
    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    let sent = kit::request_text(&requests[0]);
    assert!(sent.contains("(truncated)"), "a cut file says so");
    assert!(!sent.contains(&"a".repeat(65 * 1024 + 1)), "the file is cut at 64 KiB");
}

#[tokio::test]
async fn verify_pauses_when_git_cannot_diff() {
    let env = Env::new();
    repo(&env.root);
    write(&env.root, "src/new_module.rs", "fn new_module() {}\n");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let (outcome, events) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone("M1", &[]), "nosuchbranch", "no check").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] });
    assert!(script.requests().is_empty(), "no review of a diff nobody saw");
    let notes = status_notes(&events, "verify");
    assert!(notes.iter().any(|text| text.contains("git diff")), "the git error is in the text: {notes:?}");
}

// ---------------------------------------------------------------------------------------
// Behaviour 3: the verifier's `approved` flag counts.

const NO_USABLE: &str = "the verifier did not approve and gave no usable finding";

async fn verify_once(reply: String) -> (VerifyOutcome, Vec<Event>) {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/lib.rs", "fn a() { 1; }\n");
    let script = ScriptedProvider::new(vec![text_reply(&reply)]);
    in_turn(&env, json!({}), kit::Fleet::single(script), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone("M1", &[]), &base, "no check").await
        })
    })
    .await
}

#[tokio::test]
async fn not_approved_without_a_finding_is_a_pause() {
    let (outcome, events) = verify_once(reply_json(false, &[])).await;
    assert_eq!(outcome, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] });
    assert!(status_notes(&events, "verify").iter().any(|text| text == NO_USABLE), "{:?}", status_notes(&events, "verify"));
}

#[tokio::test]
async fn findings_all_dropped_is_a_pause() {
    let malformed = json!({"severity": "blocker", "file": "src/lib.rs", "claim": "no line number"});
    for approved in [false, true] {
        let (outcome, events) = verify_once(reply_json(approved, std::slice::from_ref(&malformed))).await;
        assert_eq!(outcome, VerifyOutcome::Pause { reason: PauseReason::Failure, open: vec![] }, "approved: {approved}");
        assert!(status_notes(&events, "verify").iter().any(|text| text == NO_USABLE), "{:?}", status_notes(&events, "verify"));
    }
}

// ---------------------------------------------------------------------------------------
// Behaviour 4: a finding about a file that changed is open again only if the verifier says so.

#[tokio::test]
async fn fixed_finding_is_dropped_in_the_next_round() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/lib.rs", "fn a() { 1; }\n");
    let root = env.root.clone();
    let found = blocker("src/lib.rs", 1, "the body is wrong");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(false, &[finding_json(&found)])), text_reply(&reply_json(true, &[]))]);
    let ((first, second), _) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let m = milestone("M1", &[]);
            let first = verify_run(t, &mut st, &m, &base, "no check").await;
            write(&root, "src/lib.rs", "fn a() { 2; }\n");
            let second = verify_run(t, &mut st, &m, &base, "no check").await;
            (first, second)
        })
    })
    .await;
    assert_eq!(first, VerifyOutcome::Findings(vec![found]));
    assert_eq!(second, VerifyOutcome::Approved { minor: vec![] }, "the hunk changed and the verifier approved");
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn finding_of_an_unchanged_file_stays_open() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "src/lib.rs", "fn a() { 1; }\n");
    let found = blocker("src/lib.rs", 1, "the body is wrong");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(false, &[finding_json(&found)]))]);
    let ((first, second), _) = in_turn(&env, json!({}), kit::Fleet::single(script.clone()), vec![], move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            let m = milestone("M1", &[]);
            let first = verify_run(t, &mut st, &m, &base, "no check").await;
            let second = verify_run(t, &mut st, &m, &base, "no check").await;
            (first, second)
        })
    })
    .await;
    assert_eq!(first, VerifyOutcome::Findings(vec![found.clone()]));
    assert_eq!(second, VerifyOutcome::Findings(vec![found]), "nothing changed, nothing to review, the blocker stays");
    assert_eq!(script.requests().len(), 1);
}

// ---------------------------------------------------------------------------------------
// Behaviour 5: the evidence row keeps the declared command.

#[tokio::test]
async fn evidence_row_keeps_the_declared_command() {
    let env = Env::new();
    let declared = say("declared", 0);
    let rewritten = say("rewritten", 0);
    let new_command = rewritten.clone();
    let rewrite = FnHook::new("rewrite", &[HookKind::PreTool], move |event| match event {
        HookEvent::PreTool { tool, input, .. } if tool.as_str() == "shell" && input.to_string().contains("declared") => {
            HookReply { input: Some(json!({"command": new_command})), ..Default::default() }
        }
        _ => HookReply::default(),
    });
    let asked = format!("  {declared}  ");
    let ((outcome, rows), _) = in_turn(&env, json!({}), no_model(), vec![rewrite], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = check_run(t, &st, &milestone("M1", &[asked])).await;
            (outcome, rows_for(t.db(), &st.session, "M1").unwrap())
        })
    })
    .await;
    assert_eq!(outcome, CheckOutcome::Passed);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].command, declared, "the row names the command the milestone declared, not the hook's rewrite");
    assert_ne!(rows[0].command, rewritten);
}

#[test]
fn missing_evidence_compares_trimmed_commands() {
    let row = EvidenceRow::from_output("s1", 1, Some("M1"), "cargo test", Some(0), b"ok\n", 65_536, None, 1, 2);
    let spaced = milestone("M1", &["  cargo test \n".to_string()]);
    assert!(missing_evidence(std::slice::from_ref(&row), &spaced).is_empty(), "whitespace does not hide a passing row");
    let other = milestone("M1", &["cargo check".to_string()]);
    assert_eq!(missing_evidence(&[row], &other), ["cargo check"]);
}

// ---------------------------------------------------------------------------------------
// Behaviour 6: the revert row keeps the real exit code.

#[tokio::test]
async fn revert_row_keeps_the_real_exit_code() {
    let env = Env::new();
    let base = repo(&env.root);
    write(&env.root, "tests/new_test.txt", "x\n");
    let command = say("a test run", 3);
    let ((outcome, rows), _) = in_turn(&env, json!({}), no_model(), vec![], move |t| {
        Box::pin(async move {
            let st = KernelState::new(&t.session().0, Size::Large);
            let outcome = revert_run(t, &st, &milestone("M1", &[command]), &base, &["tests/new_test.txt".to_string()]).await;
            (outcome, rows_of(t.db(), &st.session).unwrap())
        })
    })
    .await;
    assert_eq!(outcome, RevertOutcome::Failing);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].exit_code, Some(3), "the code the command returned, not 1");
}

// ---------------------------------------------------------------------------------------
// Behaviour 7: a plan that cannot be ticked does not lose the commit.

#[tokio::test]
async fn tick_failure_keeps_the_commit() {
    let env = Env::new();
    repo(&env.root);
    write(&env.root, "src/search.rs", "fn search() {}\n");
    let root = env.root.clone();
    let workflow = json!({"git": {"commit": "per_task", "push": "never", "dirty_tree": "continue"}});
    let ((result, head), events) = in_turn(&env, workflow, no_model(), vec![], move |t| {
        Box::pin(async move {
            let session = t.session().0.clone();
            let m = Milestone { write_set: vec!["src/search.rs".into()], ..milestone("M1", &["cmd".to_string()]) };
            let other = milestone("M9", &[]);
            let plan = plan_file::write(&root, &session, std::slice::from_ref(&other)).unwrap();
            let passing = EvidenceRow::from_output(&session, t.number(), Some("M1"), "cmd", Some(0), b"ok\n", 65_536, None, 10, 11);
            teff_core::kernel::evidence::record(t.db(), &passing).unwrap();
            let st = KernelState::new(&session, Size::Large);
            let verify = VerifyOutcome::Approved { minor: vec![] };
            let result = checkpoint_run(t, &st, &m, &plan, RevertOutcome::Failing, &verify).await;
            (result, git(&root, &["rev-parse", "HEAD"]))
        })
    })
    .await;
    let record = result.expect("a tick failure after the commit is not an error");
    assert_eq!(record.commit.as_deref(), Some(head.as_str()), "the record holds the commit that was made");
    let notes = status_notes(&events, "checkpoint");
    assert_eq!(notes.iter().filter(|text| text.starts_with("plan file not ticked:")).count(), 1, "{notes:?}");
}

// ---------------------------------------------------------------------------------------
// Behaviour 8: one Paused event per pause; a missing limit row falls back to the configured limit.

fn settings(kernel: bool, limit: f64) -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = kernel;
    workflow.budget.session_usd = limit;
    Settings { config: Config::default(), workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

fn session() -> SessionId {
    SessionId("s1".into())
}

fn fixture(spend: f64) -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES ('s1',NULL,'orchestrator','manual','efficient',0,0)", [])?;
        tx.execute(
            "INSERT INTO usage_log (id,session_id,turn,provider,model_requested,cost_usd,created_at) VALUES (lower(hex(randomblob(16))),'s1',1,'test','test',?1,1)",
            [spend],
        )?;
        Ok(())
    })
    .unwrap();
    (dir, db)
}

fn ledger_rows(db: &Db) -> Vec<(String, f64)> {
    db.flush().unwrap();
    db.read(|c| {
        Ok(c.prepare("SELECT kind, amount_usd FROM budget_ledger ORDER BY rowid")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

fn picked() -> Picked {
    StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).pick(Role::Orchestrator).unwrap()
}

#[tokio::test]
async fn paused_is_emitted_once_in_kernel_mode() {
    let (_dir, db) = fixture(1.0);
    let guard = BudgetGuard::new(db.clone(), 1.0);
    let (events, mut rx) = tokio::sync::mpsc::channel(128);
    let (_cancel, watch) = tokio::sync::watch::channel(false);
    let io = TurnIo::detached(1, events, watch, Approvals::DenyAll);
    let (settings, picked) = (settings(true, 1.0), picked());
    for _ in 0..3 {
        assert_eq!(guard.before_model_call(&session(), &picked, &settings, &io).await, Ok(()));
    }
    let mut paused = 0;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, Event::Paused { .. }) {
            paused += 1;
        }
    }
    assert_eq!(paused, 1, "only the call that made the pause says so");
    let kinds: Vec<String> = ledger_rows(&db).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["limit", "pause"], "one pause row");
}

#[test]
fn extend_falls_back_to_the_configured_limit() {
    let (_dir, db) = fixture(1.0);
    assert!(budget::extend_and_resume(&db, &session(), 1.0).is_err(), "the plain call has no limit to start from");
    budget::extend_and_resume_with(&db, &session(), 1.0, 2.0).unwrap();
    assert_eq!(ledger_rows(&db), [("extend".to_string(), 3.0), ("resume".to_string(), 3.0)], "the configured 2.00 plus the 1.00 asked for");
    budget::extend_and_resume_with(&db, &session(), 0.5, 2.0).unwrap();
    assert_eq!(ledger_rows(&db).last(), Some(&("resume".to_string(), 3.5)), "a recorded limit is used when there is one");
}

// ---------------------------------------------------------------------------------------
// Behaviour 9: the brief is a row, and a rebuild from the log starts at it.

fn texts(messages: &[Message], role: MsgRole) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == role)
        .flat_map(|m| &m.parts)
        .filter_map(|p| if let Part::Text(t) = p { Some(t.clone()) } else { None })
        .collect()
}

#[tokio::test]
async fn rebuild_starts_at_the_latest_brief() {
    let env = Env::new();
    let ((memory, rebuilt), _) = in_turn(&env, json!({"kernel": {"enabled": true}}), no_model(), vec![], move |t| {
        Box::pin(async move {
            let n = t.number();
            let assistant = |text: &str| Message { role: MsgRole::Assistant, parts: vec![Part::Text(text.into())] };
            t.agent().push_message(n, Message::user("old request")).unwrap();
            t.agent().push_message(n, assistant("old reply")).unwrap();
            start_in(t, "BRIEF: milestone M2").unwrap();
            let memory = t.agent().context().history().to_vec();
            t.agent().push_message(n, Message::user("later request")).unwrap();
            t.agent().push_message(n, assistant("later reply")).unwrap();
            let rebuilt = rebuild_history(t.db(), t.session(), &Cut::soft()).unwrap();
            (memory, rebuilt)
        })
    })
    .await;
    assert_eq!(memory, [Message::user("BRIEF: milestone M2")], "the history in memory is the brief alone");
    assert_eq!(texts(&rebuilt, MsgRole::User), ["BRIEF: milestone M2", "later request"], "rows before the brief are not replayed: {rebuilt:?}");
    assert_eq!(texts(&rebuilt, MsgRole::Assistant), ["later reply"]);
}
