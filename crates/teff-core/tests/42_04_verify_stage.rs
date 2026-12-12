//! The verify stage: typed findings, no repeats, new hunks only, three rounds, rejection only with evidence.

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
use teff_core::kernel::types::{Finding, KernelState, Milestone, PauseReason, Severity, Size, VerifyOutcome};
use teff_core::kernel::verify::{Rejection, Sidecar, finding_key, hunks_to_review, parse_reply, reject, run as verify_run};
use teff_core::models::Models;
use teff_core::protocol::Role;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::AgentInfo;
use teff_provider::Provider;
use teff_store::evidence::output_sha256;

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

/// Opens a session over the project in `env` with `models` and runs `body` in its turn.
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

/// A repository with one commit and an uncommitted change on top of it; returns the commit.
fn repo_with_change(root: &Path) -> String {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    git(root, &["config", "commit.gpgsign", "false"]);
    git(root, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "fn a() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", "chore: base"]);
    let base = git(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("src/lib.rs"), "fn a() { 1; }\n").unwrap();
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

fn finding_json(f: &Finding) -> Value {
    json!({"severity": f.severity.as_str(), "file": f.file, "line": f.line, "claim": f.claim, "evidence": f.evidence})
}

fn reply_json(approved: bool, findings: &[Value]) -> String {
    json!({"approved": approved, "findings": findings}).to_string()
}

fn reply_of(findings: &[Finding]) -> String {
    reply_json(false, &findings.iter().map(finding_json).collect::<Vec<_>>())
}

#[test]
fn parse_reply_reads_typed_findings() {
    let blocker = finding(Severity::Blocker, "src/a.rs", 12, "the loop never ends");
    let minor = finding(Severity::Minor, "src/b.rs", 3, "a name is unclear");
    let text = reply_of(&[blocker.clone(), minor.clone()]);
    let reply = parse_reply(&text).unwrap();
    assert!(!reply.approved);
    assert_eq!(reply.findings, [blocker.clone(), minor.clone()]);
    assert_eq!((reply.dropped, reply.repeats), (0, 0));
    let fenced = parse_reply(&format!("```json\n{text}\n```")).unwrap();
    assert_eq!(fenced.findings, [blocker, minor], "a fenced reply reads the same");
}

#[test]
fn finding_without_file_or_line_is_dropped() {
    let good = finding(Severity::Major, "src/a.rs", 5, "a real claim");
    let text = reply_json(
        false,
        &[
            json!({"severity": "major", "file": "", "line": 4, "claim": "no file", "evidence": "e"}),
            json!({"severity": "major", "file": "src/a.rs", "line": 0, "claim": "line zero", "evidence": "e"}),
            json!({"severity": "major", "file": "src/a.rs", "line": 4, "claim": "", "evidence": "e"}),
            finding_json(&good),
        ],
    );
    let reply = parse_reply(&text).unwrap();
    assert_eq!(reply.findings, [good]);
    assert_eq!(reply.dropped, 3);
}

#[test]
fn bad_json_is_error_bad_finding_is_not() {
    assert!(parse_reply("nope").is_err());
    assert!(parse_reply("[]").is_err(), "not an object");
    assert!(parse_reply(r#"{"findings": []}"#).is_err(), "no `approved`");
    let first = finding(Severity::Blocker, "src/a.rs", 1, "first");
    let last = finding(Severity::Minor, "src/b.rs", 2, "last");
    let text = reply_json(
        false,
        &[finding_json(&first), json!("not a finding"), json!({"severity": "urgent", "file": "x", "line": 1, "claim": "c"}), finding_json(&last)],
    );
    let reply = parse_reply(&text).expect("a bad finding does not fail the reply");
    assert_eq!(reply.findings, [first, last]);
}

#[test]
fn finding_key_ignores_case_and_spacing() {
    let key = finding_key("src/a.rs", "A  b");
    assert_eq!(key, finding_key("src/a.rs", "a b"));
    assert_eq!(key, finding_key("src/a.rs", "  a\t\n b "), "runs of whitespace collapse");
    assert_eq!(key, output_sha256(b"src/a.rs\na b"), "the SHA-256 of the file, a newline and the normalised claim");
    assert_ne!(key, finding_key("src/other.rs", "A  b"));
    assert_ne!(key, finding_key("src/a.rs", "a c"));
}

#[test]
fn repeat_is_removed_in_a_later_round() {
    let f = finding(Severity::Blocker, "src/a.rs", 12, "the loop never ends");
    let g = finding(Severity::Major, "src/a.rs", 30, "another claim");
    let mut side = Sidecar::default();
    let round_one = side.filter(parse_reply(&reply_of(std::slice::from_ref(&f))).unwrap());
    assert_eq!((round_one.findings.clone(), round_one.repeats), (vec![f.clone()], 0));
    let round_two = side.filter(parse_reply(&reply_of(std::slice::from_ref(&f))).unwrap());
    assert!(round_two.findings.is_empty(), "{:?}", round_two.findings);
    assert_eq!(round_two.repeats, 1);
    let round_three = side.filter(parse_reply(&reply_of(&[f, g.clone()])).unwrap());
    assert_eq!((round_three.findings, round_three.repeats), (vec![g], 1));
}

#[test]
fn seen_set_survives_reload() {
    let dir = tempfile::tempdir().unwrap();
    let f = finding(Severity::Blocker, "src/a.rs", 12, "the loop never ends");
    let mut side = Sidecar::default();
    let first = side.filter(parse_reply(&reply_of(std::slice::from_ref(&f))).unwrap());
    assert_eq!(first.findings, std::slice::from_ref(&f));
    side.save(dir.path(), "s1").unwrap();
    assert!(dir.path().join(".teff").join("plans").join("s1.verify.json").is_file());
    let mut again = Sidecar::load(dir.path(), "s1").unwrap();
    let second = again.filter(parse_reply(&reply_of(&[f])).unwrap());
    assert!(second.findings.is_empty());
    assert_eq!(second.repeats, 1);
    assert_eq!(Sidecar::load(dir.path(), "none").unwrap(), Sidecar::default(), "a missing file is an empty sidecar");
}

#[test]
fn round_two_reviews_only_new_hunks() {
    let diff = "diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,3 @@\n a\n-b\n+first change\n c\n\
                @@ -10,3 +10,3 @@\n d\n-e\n+second change\n f\n\
                diff --git a/y.rs b/y.rs\n--- a/y.rs\n+++ b/y.rs\n@@ -1,2 +1,2 @@\n-g\n+third change\n h\n";
    let (all, hashes) = hunks_to_review(diff, &[]);
    assert_eq!((all.len(), hashes.len()), (3, 3), "round one reviews the whole diff");
    assert_eq!(hashes.iter().collect::<std::collections::HashSet<_>>().len(), 3, "each hunk has its own hash");
    let (fresh, again) = hunks_to_review(diff, &hashes[..2]);
    assert_eq!(fresh.len(), 1, "{fresh:?}");
    assert!(fresh[0].contains("third change"), "{}", fresh[0]);
    assert_eq!(again, hashes, "every hash of this round comes back");
    assert!(hunks_to_review(diff, &hashes).0.is_empty(), "nothing new, nothing to review");
}

#[tokio::test]
async fn fourth_round_is_a_pause() {
    let env = Env::new();
    let base = repo_with_change(&env.root);
    let root = env.root.clone();
    let open = finding(Severity::Blocker, "src/lib.rs", 1, "still wrong");
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let kept = open.clone();
    let outcome = in_turn(&env, kit::Fleet::single(script.clone()), move |t| {
        Box::pin(async move {
            let session = t.session().0.clone();
            Sidecar { open: vec![kept], ..Default::default() }.save(&root, &session).unwrap();
            let mut st = KernelState::new(&session, Size::Large);
            st.verify_round = 3;
            verify_run(t, &mut st, &milestone(), &base, "cargo test: exit 0").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Pause { reason: PauseReason::VerifyRounds, open: vec![open] });
    assert!(script.requests().is_empty(), "no fourth review: {} model calls", script.requests().len());
}

#[tokio::test]
async fn minor_findings_do_not_block() {
    let env = Env::new();
    let base = repo_with_change(&env.root);
    let minors = [finding(Severity::Minor, "src/lib.rs", 1, "a name is unclear"), finding(Severity::Minor, "src/lib.rs", 1, "a comment is stale")];
    let text = reply_json(true, &minors.iter().map(finding_json).collect::<Vec<_>>());
    let script = ScriptedProvider::new(vec![text_reply(&text)]);
    let outcome = in_turn(&env, kit::Fleet::single(script.clone()), move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone(), &base, "cargo test: exit 0").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Approved { minor: minors.to_vec() });
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn verifier_avoids_writer_model() {
    let env = Env::new();
    let base = repo_with_change(&env.root);
    let writer = ScriptedProvider::new(vec![]);
    let verifier = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let (w, v): (Arc<dyn Provider>, Arc<dyn Provider>) = (Arc::new(writer.clone()), Arc::new(verifier.clone()));
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("w", w.clone())]),
        (Role::Implementor, vec![("w", w.clone())]),
        (Role::Worker, vec![("w", w.clone())]),
        (Role::Utility, vec![("w", w.clone())]),
        (Role::Reviewer, vec![("w", w), ("v", v)]),
    ]);
    let models: Arc<dyn Models> = fleet.clone();
    let outcome = in_turn(&env, models, move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone(), &base, "cargo test: exit 0").await
        })
    })
    .await;
    assert_eq!(outcome, VerifyOutcome::Approved { minor: vec![] });
    assert_eq!(verifier.requests().len(), 1, "the verifier ran on the other model");
    assert!(writer.requests().is_empty(), "the writer's model was not asked");
    assert!(!fleet.models_used(Role::Reviewer).contains(&"w".to_string()), "{:?}", fleet.models_used(Role::Reviewer));
}

#[tokio::test]
async fn verifier_has_no_write_tool() {
    let env = Env::new();
    let base = repo_with_change(&env.root);
    let script = ScriptedProvider::new(vec![text_reply(&reply_json(true, &[]))]);
    let writable = in_turn(&env, kit::Fleet::single(script.clone()), move |t| {
        Box::pin(async move {
            let mut st = KernelState::new(&t.session().0, Size::Large);
            verify_run(t, &mut st, &milestone(), &base, "cargo test: exit 0").await;
            let info = AgentInfo { role: Role::Implementor, depth: 0, writes: true, mcp: Vec::new(), skills: None };
            let (tools, _) = t.shared().tools_for(&info);
            tools.iter().filter(|tool| !tool.def().read_only).map(|tool| tool.def().name.clone()).collect::<Vec<String>>()
        })
    })
    .await;
    assert!(!writable.is_empty(), "the session has tools that write, so the check below means something");
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "the verifier made one call");
    let offered: Vec<String> = requests[0].tools.iter().map(|tool| tool.name.clone()).collect();
    assert!(!offered.is_empty(), "the verifier has read tools");
    let wrong: Vec<&String> = offered.iter().filter(|name| writable.contains(name)).collect();
    assert!(wrong.is_empty(), "the verifier was offered tools that write: {wrong:?}");
}

#[test]
fn reject_needs_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (finding(Severity::Blocker, "src/a.rs", 4, "wrong"), finding(Severity::Major, "src/b.rs", 7, "also wrong"));
    let mut open = vec![a.clone(), b.clone()];
    let sha = "ab".repeat(32);
    let no_command = Rejection::Command { command: String::new(), exit_code: 0, sha256: sha.clone() };
    assert_eq!(reject(dir.path(), "s1", &mut open, &a, no_command), Err("rejection needs evidence".to_string()));
    let no_quote = Rejection::Quote { file: "src/b.rs".into(), line: 7, text: String::new() };
    assert_eq!(reject(dir.path(), "s1", &mut open, &b, no_quote), Err("rejection needs evidence".to_string()));
    assert_eq!(open, [a.clone(), b.clone()], "a refused rejection removes nothing");
    let by_command = Rejection::Command { command: "cargo test".into(), exit_code: 0, sha256: sha };
    reject(dir.path(), "s1", &mut open, &a, by_command.clone()).unwrap();
    assert_eq!(open, std::slice::from_ref(&b));
    let by_quote = Rejection::Quote { file: "src/b.rs".into(), line: 7, text: "let x = 1;".into() };
    reject(dir.path(), "s1", &mut open, &b, by_quote.clone()).unwrap();
    assert!(open.is_empty());
    let recorded = Sidecar::load(dir.path(), "s1").unwrap().rejected;
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!((recorded[0].key.clone(), recorded[0].why.clone()), (finding_key(&a.file, &a.claim), by_command));
    assert_eq!((recorded[1].key.clone(), recorded[1].why.clone()), (finding_key(&b.file, &b.claim), by_quote));
}
