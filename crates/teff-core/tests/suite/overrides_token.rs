//! Single-use tokens bound to the exact action and rule (phase 13 unit 03).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_core::overrides::{
    GrantPath, IntentOracle, IntentRequest, OverrideGate, Refused, Resolution, RuleId, UserInputLog,
};
use teff_core::protocol::Role;

struct Stub {
    answers: Mutex<VecDeque<Option<bool>>>,
    calls: AtomicUsize,
}

impl Stub {
    fn new(answers: &[Option<bool>]) -> Arc<Self> {
        Arc::new(Stub { answers: Mutex::new(answers.iter().copied().collect()), calls: AtomicUsize::new(0) })
    }
}

impl IntentOracle for Stub {
    fn authorises<'a>(&'a self, _req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answers.lock().unwrap().pop_front().flatten();
        Box::pin(async move { answer })
    }
}

fn refused(rule: RuleId, command: &str) -> Refused {
    Refused { rule, action: command.into(), command: Some(command.into()), paths: vec![], detail: String::new() }
}

fn gate_at(start: i64, answers: &[Option<bool>]) -> (OverrideGate, Arc<AtomicI64>) {
    let gate = OverrideGate::new(None, Arc::new(UserInputLog::new()));
    gate.set_intent(Stub::new(answers));
    let now = Arc::new(AtomicI64::new(start));
    let clock = now.clone();
    gate.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    (gate, now)
}

async fn ask(gate: &OverrideGate, r: &Refused) -> Resolution {
    gate.resolve(r, Role::Orchestrator, Some("s")).await
}

fn is_ask(r: &Resolution) -> bool {
    matches!(r, Resolution::Ask { .. })
}

/// A refusal is seen, then `/override` mints a token for it.
async fn minted(gate: &OverrideGate, r: &Refused) {
    assert!(is_ask(&ask(gate, r).await));
    gate.grant_from_command(1, "yes, push it").await.unwrap();
}

#[tokio::test]
async fn a_token_is_consumed_once() {
    let (gate, _) = gate_at(1_000, &[Some(true)]);
    let r = refused(RuleId::GitPushKind, "git push origin x");
    minted(&gate, &r).await;
    assert_eq!(gate.active().len(), 1);
    assert_eq!(ask(&gate, &r).await, Resolution::Granted { path: GrantPath::Token });
    assert!(gate.active().is_empty());
    assert!(is_ask(&ask(&gate, &r).await));
}

#[tokio::test]
async fn a_token_lives_exactly_600_000_ms() {
    let r = refused(RuleId::GitPushKind, "git push origin x");
    let (gate, now) = gate_at(1_000, &[Some(true)]);
    minted(&gate, &r).await;
    assert_eq!(gate.active()[0].expires_at_ms, 601_000);
    now.store(1_000 + 599_999, Ordering::SeqCst);
    assert_eq!(gate.active().len(), 1);
    assert_eq!(ask(&gate, &r).await, Resolution::Granted { path: GrantPath::Token });

    let (gate, now) = gate_at(1_000, &[Some(true)]);
    minted(&gate, &r).await;
    now.store(1_000 + 600_000, Ordering::SeqCst);
    assert!(gate.active().is_empty());
    assert!(is_ask(&ask(&gate, &r).await));
}

#[tokio::test]
async fn a_token_matches_only_its_own_command_and_rule() {
    let (gate, _) = gate_at(0, &[Some(true)]);
    let r = refused(RuleId::GitPushKind, "git push origin x");
    minted(&gate, &r).await;
    let other_command = refused(RuleId::GitPushKind, "git push origin y");
    let other_rule = refused(RuleId::GitPushNever, "git push origin x");
    assert_ne!(r.hash(), other_command.hash());
    assert_ne!(r.hash(), other_rule.hash());
    assert!(is_ask(&ask(&gate, &other_command).await));
    assert!(is_ask(&ask(&gate, &other_rule).await));
    assert_eq!(gate.active().len(), 1);
    assert_eq!(ask(&gate, &r).await, Resolution::Granted { path: GrantPath::Token });
}

#[tokio::test]
async fn whitespace_in_the_command_does_not_matter() {
    let (gate, _) = gate_at(0, &[Some(true)]);
    minted(&gate, &refused(RuleId::GitPushKind, "git push origin x")).await;
    let spaced = refused(RuleId::GitPushKind, "git   push\torigin  x ");
    assert_eq!(ask(&gate, &spaced).await, Resolution::Granted { path: GrantPath::Token });
}

#[tokio::test]
async fn paths_are_compared_sorted() {
    let (gate, _) = gate_at(0, &[Some(true)]);
    let by_paths = |paths: &[&str]| Refused {
        rule: RuleId::DenyRule("rm *".into()),
        action: "remove files".into(),
        command: None,
        paths: paths.iter().map(|p| p.to_string()).collect(),
        detail: String::new(),
    };
    assert_ne!(by_paths(&["a", "b"]).hash(), by_paths(&["a", "c"]).hash());
    assert_eq!(by_paths(&["a", "b"]).hash(), by_paths(&["b", "a"]).hash());
    assert!(is_ask(&ask(&gate, &by_paths(&["a", "b"])).await));
    // A paths refusal names no verb, so the command cannot mint for it.
    assert!(gate.grant_from_command(1, "delete them").await.is_err());
    assert!(gate.active().is_empty());
}

#[tokio::test]
async fn no_token_without_a_yes() {
    let r = refused(RuleId::GitPushKind, "git push origin x");
    for answer in [Some(false), None] {
        let (gate, _) = gate_at(0, &[answer]);
        assert!(is_ask(&ask(&gate, &r).await));
        assert!(gate.grant_from_command(1, "push it").await.is_err());
        assert!(gate.active().is_empty());
        assert!(is_ask(&ask(&gate, &r).await));
    }
}
