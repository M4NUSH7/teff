//! A report that names a file or line that does not exist is marked before anyone acts on it; a turn records how much it changed (51-03).

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, finish, prompt, run_turn, started, until};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::facts::{FactKind, Facts};
use teff_core::kernel::cites::{Cite, check};
use teff_core::kernel::types::{Finding, KernelState, Milestone, Severity, Size, VerifyOutcome};
use teff_core::kernel::verify::run as verify_run;
use teff_core::models::Models;
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};

// ---------------------------------------------------------------------------------------
// `cites::check`

fn project() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    (dir, root)
}

#[test]
fn file_and_line_must_exist() {
    let (_dir, root) = project();
    std::fs::write(root.join("src/a.rs"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(root.join("src/bare.rs"), "no newline at the end").unwrap();
    assert_eq!(check(&root, "src/a.rs", Some(1)), Cite::Ok);
    assert_eq!(check(&root, "src/a.rs", Some(3)), Cite::Ok, "the last line is a line");
    assert_eq!(check(&root, "src/a.rs", Some(4)), Cite::NoLine, "a line after the last one");
    assert_eq!(check(&root, "src/a.rs", None), Cite::Ok, "no line number checks the file only");
    assert_eq!(check(&root, "src/missing.rs", Some(1)), Cite::NoFile);
    assert_eq!(check(&root, "src/missing.rs", None), Cite::NoFile);
    assert_eq!(check(&root, "src/bare.rs", Some(1)), Cite::Ok);
    assert_eq!(check(&root, "src/bare.rs", Some(2)), Cite::NoLine);
}

#[cfg(unix)]
fn link(target: &Path, at: &Path) -> bool {
    std::os::unix::fs::symlink(target, at).is_ok()
}

#[cfg(windows)]
fn link(target: &Path, at: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, at).is_ok()
}

#[cfg(not(any(unix, windows)))]
fn link(_target: &Path, _at: &Path) -> bool {
    false
}

#[test]
fn path_outside_the_root_is_outside() {
    let (dir, root) = project();
    let secret = dir.path().join("secret.txt");
    std::fs::write(&secret, "one\ntwo\n").unwrap();
    std::fs::write(root.join("src/a.rs"), "one\n").unwrap();
    assert_eq!(check(&root, "../secret.txt", Some(1)), Cite::Outside, "a path that climbs out of the root");
    assert_eq!(check(&root, "src/../../secret.txt", None), Cite::Outside);
    assert_eq!(check(&root, &secret.display().to_string(), Some(1)), Cite::Outside, "an absolute path to a file outside");
    if link(&secret, &root.join("src/link.txt")) {
        assert_eq!(check(&root, "src/link.txt", Some(1)), Cite::Outside, "a link that leaves the root is resolved");
    }
    assert_eq!(check(&root, "src/a.rs", Some(1)), Cite::Ok, "a file inside the root is not touched by the rule");
}

#[test]
fn large_and_binary_files_pass() {
    let (_dir, root) = project();
    std::fs::write(root.join("src/small.txt"), "one\ntwo\n").unwrap();
    assert_eq!(check(&root, "src/small.txt", Some(9)), Cite::NoLine, "a small text file is still read");
    let big = vec![b'a'; 6 * 1024 * 1024];
    std::fs::write(root.join("src/big.txt"), &big).unwrap();
    assert_eq!(check(&root, "src/big.txt", Some(5)), Cite::Ok, "a file over 5 MiB exists, and that is all that is checked");
    assert_eq!(check(&root, "src/big.txt", Some(900_000)), Cite::Ok);
    let png: [u8; 12] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0xfe, 0x00, 0x80];
    std::fs::write(root.join("src/pic.png"), png).unwrap();
    assert_eq!(check(&root, "src/pic.png", Some(3)), Cite::Ok, "a file that is not UTF-8 exists");
    assert_eq!(check(&root, "src/pic.png", None), Cite::Ok);
}

// ---------------------------------------------------------------------------------------
// The verifier: findings that point at nothing.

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

/// Opens a session over the project in `env` with `models` and runs `body` in its turn; the events of the turn come back with its result.
async fn in_turn<R, F>(env: &Env, models: Arc<dyn Models>, body: F) -> (R, Vec<Event>)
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

/// A repository with one commit and, on top of it, an edit of `src/lib.rs` and the deletion of `src/old.rs`; returns the commit.
fn repo_with_change(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
    std::fs::write(root.join("src/old.rs"), "fn x() {}\nfn y() {}\nfn z() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("src/lib.rs"), "fn a() { 1; }\n").unwrap();
    std::fs::remove_file(root.join("src/old.rs")).unwrap();
    base
}

fn milestone() -> Milestone {
    Milestone {
        id: "M1".into(),
        title: "change a".into(),
        goal: "change a".into(),
        write_set: vec!["src/lib.rs".into()],
        commands: vec!["cargo test".into()],
        done: false,
    }
}

fn finding(severity: Severity, file: &str, line: u32, claim: &str) -> Finding {
    Finding { severity, file: file.into(), line, claim: claim.into(), evidence: format!("evidence for {claim}") }
}

fn reply_of(approved: bool, findings: &[&Finding]) -> String {
    let items: Vec<Value> = findings
        .iter()
        .map(|f| json!({"severity": f.severity.as_str(), "file": f.file, "line": f.line, "claim": f.claim, "evidence": f.evidence}))
        .collect();
    json!({"approved": approved, "findings": items}).to_string()
}

/// The texts of the `verify` status notes among `events`.
fn verify_notes(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatusNote { key, text } if key == "verify" => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// One verify round over `repo_with_change`, with `replies` as the verifier's answers.
async fn verify_round(replies: Vec<String>) -> (VerifyOutcome, Vec<Event>, ScriptedProvider) {
    let env = Env::new();
    let base = repo_with_change(&env.root);
    let script = ScriptedProvider::new(replies.iter().map(|r| text_reply(r)).collect());
    let (outcome, events) = in_turn(&env, kit::Fleet::single(script.clone()), move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone(), &base, "cargo test: exit 0").await
        })
    })
    .await;
    (outcome, events, script)
}

#[tokio::test]
async fn made_up_finding_is_dropped_and_counted() {
    let real = finding(Severity::Blocker, "src/lib.rs", 1, "the body is wrong");
    let no_file = finding(Severity::Major, "src/ghost.rs", 9, "a claim about a file that is not there");
    let no_line = finding(Severity::Major, "src/lib.rs", 99, "a claim about a line that is not there");
    let (outcome, events, script) = verify_round(vec![reply_of(false, &[&real, &no_file, &no_line])]).await;
    assert_eq!(outcome, VerifyOutcome::Findings(vec![real]), "only the finding that points at something is kept");
    assert_eq!(script.requests().len(), 1, "a reply with a real finding is not asked again");
    let notes = verify_notes(&events);
    assert!(notes.iter().any(|n| n.contains("dropped") && n.contains('2')), "the two made up findings are counted: {notes:?}");
}

#[tokio::test]
async fn deleted_file_is_accepted() {
    let on_deleted = finding(Severity::Blocker, "src/old.rs", 2, "the helper was removed while it is still used");
    let no_file = finding(Severity::Major, "src/ghost.rs", 9, "a claim about a file that is not there");
    let (outcome, _events, _script) = verify_round(vec![reply_of(false, &[&on_deleted, &no_file])]).await;
    assert_eq!(outcome, VerifyOutcome::Findings(vec![on_deleted]), "a file the change deleted is named by the diff, so its finding stays");
}

#[tokio::test]
async fn all_made_up_asks_once_more_then_passes() {
    let one = finding(Severity::Blocker, "src/ghost.rs", 9, "a claim about a file that is not there");
    let two = finding(Severity::Blocker, "src/other_ghost.rs", 3, "another claim about a file that is not there");
    let reply = reply_of(false, &[&one, &two]);
    let (outcome, events, script) = verify_round(vec![reply.clone(), reply]).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 2, "the verifier is asked once more, and no third time");
    let first = kit::request_text(&requests[0]);
    let second = kit::request_text(&requests[1]);
    assert!(!first.contains("ghost"), "the first prompt names no bad location");
    assert!(second.contains("src/ghost.rs") && second.contains("src/other_ghost.rs"), "the second prompt lists the locations: {second}");
    assert_eq!(outcome, VerifyOutcome::Approved { minor: Vec::new() }, "a made up finding cannot block a milestone");
    let notes = verify_notes(&events);
    let lower: Vec<String> = notes.iter().map(|n| n.to_lowercase()).collect();
    assert!(lower.iter().any(|n| n.contains("approved") || n.contains("not found") || n.contains("does not exist")), "approved with a note: {notes:?}");
}

// ---------------------------------------------------------------------------------------
// A helper agent's answer, marked.

#[tokio::test]
async fn helper_answer_is_marked() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\n[permissions]\nmode='auto'\n").unwrap();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    std::fs::write(env.root.join("src/a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    let found = json!({
        "files": [],
        "snippets": [
            {"location": "src/a.rs:1", "text": "fn a() {}"},
            {"location": "src/a.rs:2", "text": "fn b() {}"},
            {"location": "src/missing.rs:7", "text": "fn gone() {}"},
        ],
        "summary": "found three places",
    })
    .to_string();
    let orch = ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("explore", "look around")]), text_reply("done")]);
    let seen = orch.clone();
    let explorer = ScriptedProvider::new(vec![text_reply(&found)]);
    let fleet = kit::Fleet::with(vec![(Role::Orchestrator, vec![("o", Arc::new(orch) as _)]), (Role::Worker, vec![("w", Arc::new(explorer) as _)])]);
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        started(&mut front).await;
        prompt(&mut front, "go").await;
        until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await
    })
    .await
    .expect("the turn did not end within 10 s");
    finish(front, handle).await;

    assert!(kit::errors(&events).is_empty(), "{events:?}");
    let summaries: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentStopped { ok: true, summary, .. } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 1, "{events:?}");
    assert!(summaries[0].contains("1 of 3 locations were not found"), "{:?}", summaries[0]);
    let answer = kit::request_text(seen.requests().last().expect("the orchestrator read the answer"));
    assert!(answer.contains("src/missing.rs:7 (not found)"), "the made up location is marked: {answer}");
    assert!(!answer.contains("src/a.rs:1 (not found)") && !answer.contains("src/a.rs:2 (not found)"), "the real ones are not: {answer}");
    assert!(answer.contains("fn gone() {}"), "the answer stays whole: {answer}");
}

// ---------------------------------------------------------------------------------------
// The size of a turn's change.

/// The detail of the `turn` fact of the first turn of a session that ran `replies`, over a project holding `files`.
async fn turn_detail(replies: Vec<Vec<teff_provider::StreamEvent>>, files: &[(&str, &str)]) -> Value {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
    for (name, text) in files {
        std::fs::write(env.root.join(name), text).unwrap();
    }
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(replies), Approvals::Interactive, |_| {});
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let facts = Facts::new(Arc::new(env.db())).for_turn(&session, 1).unwrap();
    facts
        .into_iter()
        .filter(|f| f.fact.kind == FactKind::Turn)
        .filter_map(|f| f.fact.detail)
        .find(|d| d.get("model_calls").is_some())
        .expect("the turn fact")
}

#[tokio::test]
async fn turn_records_the_diff_size() {
    let edits = tool_reply(
        "",
        &[
            ("e1", "edit", json!({"path": "a.txt", "old": "a1\na2", "new": "n1\nn2\nn3\nn4\nn5\nn6"})),
            ("e2", "edit", json!({"path": "b.txt", "old": "b1", "new": "m1\nm2\nm3\nm4"})),
        ],
    );
    let detail = turn_detail(vec![edits, text_reply("changed two files")], &[("a.txt", "a1\na2\n"), ("b.txt", "b1\n")]).await;
    assert_eq!(detail["diff"]["files"], 2, "{detail}");
    assert_eq!(detail["diff"]["added"], 10, "{detail}");
    assert_eq!(detail["diff"]["removed"], 3, "{detail}");

    let quiet = turn_detail(vec![text_reply("nothing to change")], &[("a.txt", "a1\n")]).await;
    assert!(quiet.get("diff").is_none(), "a turn with no change writes no diff: {quiet}");
}
