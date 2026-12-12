//! The resolve order of the override gate (phase 13 unit 03): token, prefilter, intent, prompt.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_core::overrides::{
    GrantPath, IntentOracle, IntentRequest, OverrideGate, Refused, Resolution, RuleId, UserInputLog,
};
use teff_core::protocol::Role;
use teff_store::Db;

#[derive(Default)]
struct Stub {
    answers: Mutex<VecDeque<Option<bool>>>,
    calls: AtomicUsize,
    seen: Mutex<Vec<(String, String, String)>>,
}

impl Stub {
    fn new(answers: &[Option<bool>]) -> Arc<Self> {
        Arc::new(Stub { answers: Mutex::new(answers.iter().copied().collect()), ..Default::default() })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl IntentOracle for Stub {
    fn authorises<'a>(&'a self, req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push((req.user_text.into(), req.action.into(), req.rule.into()));
        let answer = self.answers.lock().unwrap().pop_front().flatten();
        Box::pin(async move { answer })
    }
}

struct Kit {
    gate: OverrideGate,
    log: Arc<UserInputLog>,
    stub: Arc<Stub>,
    db: Arc<Db>,
    _dir: tempfile::TempDir,
}

fn kit(answers: &[Option<bool>]) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let log = Arc::new(UserInputLog::new());
    let gate = OverrideGate::new(Some(db.clone()), log.clone());
    let stub = Stub::new(answers);
    gate.set_intent(stub.clone());
    Kit { gate, log, stub, db, _dir: dir }
}

fn refused() -> Refused {
    Refused {
        rule: RuleId::GitPushNever,
        action: "git push --force origin x".into(),
        command: Some("git push --force origin x".into()),
        paths: vec![],
        detail: "workflow.git.push is never".into(),
    }
}

type Row = (String, String, String, Option<String>);

fn rows(k: &Kit) -> Vec<Row> {
    k.gate.recent(20).into_iter().map(|r| (r.rule, r.path, r.outcome, r.judge_answer)).collect()
}

fn row(path: &str, outcome: &str, judge: &str) -> Row {
    ("git.push.never".into(), path.into(), outcome.into(), Some(judge.into()))
}

fn asked() -> Resolution {
    Resolution::Ask { reason: "override needed: git push is set to never. Allow this exact action once?".into() }
}

#[tokio::test]
async fn a_yes_grants_by_intent_and_writes_one_used_row() {
    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "please push the branch");
    let got = k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await;
    assert_eq!(got, Resolution::Granted { path: GrantPath::Intent });
    assert_eq!(rows(&k), [row("A", "used", "yes")]);
    let seen = k.stub.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "please push the branch");
    assert_eq!(seen[0].1, "git push --force origin x");
    assert!(seen[0].2.contains("git push is set to never") && seen[0].2.contains("workflow.git.push is never"));
    // Path A leaves no token to reuse.
    assert!(k.gate.active().is_empty());
}

#[tokio::test]
async fn no_and_unsure_give_a_prompt() {
    for (answer, judge) in [(Some(false), "no"), (None, "unknown")] {
        let k = kit(&[answer]);
        k.log.record_prompt_for_test("s", "please push the branch");
        assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
        assert_eq!(k.stub.calls(), 1);
        assert_eq!(rows(&k), [row("B", "asked", judge)]);
    }
}

#[tokio::test]
async fn the_oracle_is_not_asked_without_a_clean_user_verb() {
    let skipped = |k: &Kit| {
        assert_eq!(k.stub.calls(), 0);
        assert_eq!(rows(k), [row("B", "asked", "skipped")]);
    };
    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "don't push yet");
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    skipped(&k);

    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "looks good");
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    skipped(&k);

    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "please push the branch");
    assert_eq!(k.gate.resolve(&refused(), Role::Worker, Some("s")).await, asked());
    skipped(&k);

    let k = kit(&[Some(true)]);
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    skipped(&k);

    // Another session's text is not this session's turn.
    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("other", "please push the branch");
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    skipped(&k);

    // An override text typed since the prompt counts with it; a negation in it sends the turn to the prompt.
    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "please push the branch");
    k.log.record_override_text_for_test("s", "no, never push it");
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    skipped(&k);
}

#[tokio::test]
async fn no_oracle_means_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(UserInputLog::new());
    let gate = OverrideGate::new(Some(Arc::new(Db::open(&dir.path().join("teff.db")).unwrap())), log.clone());
    log.record_prompt_for_test("s", "please push the branch");
    assert_eq!(gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
}

#[tokio::test]
async fn the_session_defaults_to_the_latest_one() {
    let k = kit(&[Some(true)]);
    k.log.record_prompt_for_test("s", "please push the branch");
    let got = k.gate.resolve(&refused(), Role::Orchestrator, None).await;
    assert_eq!(got, Resolution::Granted { path: GrantPath::Intent });
    k.db.flush().unwrap();
    let sessions: Vec<Option<String>> = k
        .db
        .read(|c| {
            let mut s = c.prepare("SELECT session_id FROM overrides")?;
            Ok(s.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(sessions, [Some("s".to_string())]);
}

#[tokio::test]
async fn headless_refuses_and_logs_one_refused_row() {
    let k = kit(&[Some(true)]);
    k.gate.set_interactive(false);
    k.log.record_prompt_for_test("s", "please push the branch");
    let got = k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await;
    assert_eq!(got, Resolution::Refuse { reason: "override unavailable (no user); next: run it again in an interactive session".into() });
    assert_eq!(k.stub.calls(), 0);
    assert_eq!(rows(&k), [row("B", "refused", "skipped")]);
    assert_eq!(k.gate.pending().len(), 1);
    assert!(k.gate.grant_from_command(1, "push it").await.is_err());
}

#[tokio::test]
async fn a_command_token_resolves_once_then_the_same_refusal_asks_again() {
    let k = kit(&[Some(true)]);
    assert_eq!(k.gate.resolve(&refused(), Role::Orchestrator, Some("s")).await, asked());
    let ready = k.gate.grant_from_command(1, "yes, push it").await.unwrap();
    assert_eq!(ready, "override ready for git push --force origin x, expires in 10 minutes; ask the model to retry it");
    assert_eq!(k.gate.resolve(&refused(), Role::Worker, Some("s")).await, Resolution::Granted { path: GrantPath::Token });
    assert_eq!(k.gate.resolve(&refused(), Role::Worker, Some("s")).await, asked());
    let outcomes: Vec<(String, String)> = k.gate.recent(20).into_iter().map(|r| (r.path, r.outcome)).collect();
    assert!(outcomes.contains(&("command".into(), "used".into())), "{outcomes:?}");
    assert!(!outcomes.iter().any(|(_, o)| o == "granted"), "{outcomes:?}");
}

#[tokio::test]
async fn the_pending_ring_keeps_three_newest_without_duplicates() {
    let k = kit(&[]);
    let one = |n: u32| Refused {
        action: format!("git push origin b{n}"),
        command: Some(format!("git push origin b{n}")),
        ..refused()
    };
    for n in [1, 2, 3, 2, 4] {
        k.gate.resolve(&one(n), Role::Orchestrator, Some("s")).await;
    }
    let pending = k.gate.pending();
    let actions: Vec<&str> = pending.iter().map(|p| p.action.as_str()).collect();
    assert_eq!(actions, ["git push origin b4", "git push origin b2", "git push origin b3"]);
    assert_eq!(pending.iter().map(|p| p.n).collect::<Vec<_>>(), [1, 2, 3]);
}
