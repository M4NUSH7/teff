//! `/override` in a scripted session (phase 13 unit 03): it talks to the gate and nothing else.

use crate::commands_common;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::overrides::{IntentOracle, IntentRequest, OverrideGate, Refused, Resolution, RuleId, UserInputLog};
use teff_core::protocol::{Event, FrontEnd, Role};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};

struct Stub {
    answers: Mutex<VecDeque<Option<bool>>>,
    calls: AtomicUsize,
}

impl IntentOracle for Stub {
    fn authorises<'a>(&'a self, _req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answers.lock().unwrap().pop_front().flatten();
        Box::pin(async move { answer })
    }
}

struct Kit {
    _env: Env,
    front: FrontEnd,
    handle: SessionHandle,
    gate: Arc<OverrideGate>,
    log: Arc<UserInputLog>,
    stub: Arc<Stub>,
    session: String,
}

fn refused() -> Refused {
    Refused {
        rule: RuleId::GitPushKind,
        action: "git push origin x".into(),
        command: Some("git push origin x".into()),
        paths: vec![],
        detail: String::new(),
    }
}

async fn kit(answers: &[Option<bool>], oracle: bool, seeded: bool) -> Kit {
    let env = Env::new();
    let slot = Arc::new(Mutex::new(None));
    let taken = slot.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        *taken.lock().unwrap() = b.get::<OverrideGate>();
    });
    let gate = slot.lock().unwrap().clone().expect("the session wiring installs the override gate");
    let log = gate.log().clone();
    let stub = Arc::new(Stub { answers: Mutex::new(answers.iter().copied().collect()), calls: AtomicUsize::new(0) });
    if oracle {
        gate.set_intent(stub.clone());
    }
    if seeded {
        let got = gate.resolve(&refused(), Role::Orchestrator, Some("seed")).await;
        assert!(matches!(got, Resolution::Ask { .. }));
    }
    let (session, _) = start(&mut front).await;
    Kit { _env: env, front, handle, gate, log, stub, session: session.0 }
}

fn texts(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| if let Event::Text { text, .. } = e { Some(text.clone()) } else { None }).collect()
}

fn errors(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| if let Event::Error { message } = e { Some(message.clone()) } else { None }).collect()
}

async fn run(k: &mut Kit, args: &str) -> Vec<Event> {
    command(&mut k.front, "override", args).await
}

async fn one_error(k: &mut Kit, args: &str) -> String {
    let events = run(k, args).await;
    assert!(texts(&events).is_empty(), "{events:?}");
    let mut errs = errors(&events);
    assert_eq!(errs.len(), 1, "{events:?}");
    errs.remove(0)
}

#[tokio::test]
async fn a_yes_prints_the_ready_line_and_leaves_an_active_token() {
    let mut k = kit(&[Some(true)], true, true).await;
    let events = run(&mut k, "1 yes push it").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(
        texts(&events),
        ["override ready for git push origin x, expires in 10 minutes; ask the model to retry it"]
    );
    assert_eq!(k.gate.active().len(), 1);
    assert_eq!(k.stub.calls.load(Ordering::SeqCst), 1);
    // The decision text is in the log, under this session, as an override text.
    let turn = k.log.current_turn(Some(&k.session));
    assert_eq!(turn.len(), 1);
    assert_eq!(turn[0].text, "yes push it");
    // The command ran nothing: the same refusal still resolves through the token, once.
    let got = k.gate.resolve(&refused(), Role::Worker, Some("seed")).await;
    assert!(matches!(got, Resolution::Granted { .. }));
    finish(k.front, k.handle).await;
}

#[tokio::test]
async fn the_number_defaults_to_the_newest_and_reaches_older_refusals() {
    let mut k = kit(&[Some(true)], true, true).await;
    let older = Refused { action: "git push origin y".into(), command: Some("git push origin y".into()), ..refused() };
    k.gate.resolve(&older, Role::Orchestrator, Some("seed")).await;
    let events = run(&mut k, "2 push the first one").await;
    assert_eq!(
        texts(&events),
        ["override ready for git push origin x, expires in 10 minutes; ask the model to retry it"]
    );
    finish(k.front, k.handle).await;
}

#[tokio::test]
async fn failures_are_one_line_errors() {
    let mut k = kit(&[], true, false).await;
    assert_eq!(one_error(&mut k, "1 push it").await, "nothing was refused recently; next: retry the refused action, then /override");
    // The text is logged even when nothing was refused.
    assert_eq!(k.log.current_turn(Some(&k.session)).len(), 1);
    finish(k.front, k.handle).await;

    let mut k = kit(&[Some(true)], true, true).await;
    assert!(one_error(&mut k, "7 push it").await.contains("1 to 3"));
    assert!(one_error(&mut k, "0 push it").await.contains("1 to 3"));
    assert!(one_error(&mut k, "2").await.contains("/override [n] <decision>"));
    assert!(one_error(&mut k, "   2   ").await.contains("/override [n] <decision>"));
    assert_eq!(one_error(&mut k, "3 push it").await, "nothing was refused recently; next: retry the refused action, then /override");
    assert_eq!(one_error(&mut k, "don't push it").await, "the message says not to");
    assert_eq!(one_error(&mut k, "looks good").await, "the message does not name push");
    assert!(k.log.current_turn(Some(&k.session)).iter().all(|e| e.text != "7 push it"));
    assert_eq!(k.stub.calls.load(Ordering::SeqCst), 0);
    assert!(k.gate.active().is_empty());
    finish(k.front, k.handle).await;

    let mut k = kit(&[None], true, true).await;
    assert!(one_error(&mut k, "push it").await.contains("the judge was unsure"));
    assert!(k.gate.active().is_empty());
    finish(k.front, k.handle).await;

    let mut k = kit(&[Some(false)], true, true).await;
    assert!(one_error(&mut k, "push it").await.contains("did not read the message as permission"));
    finish(k.front, k.handle).await;

    let mut k = kit(&[], false, true).await;
    assert_eq!(one_error(&mut k, "push it").await, "no judge is available");
    finish(k.front, k.handle).await;
}

#[tokio::test]
async fn alone_it_lists_what_is_pending_and_active() {
    let mut k = kit(&[Some(true)], true, false).await;
    let events = run(&mut k, "").await;
    assert_eq!(texts(&events), ["nothing was refused recently; next: retry the refused action, then /override"]);

    k.gate.resolve(&refused(), Role::Orchestrator, Some("seed")).await;
    run(&mut k, "push it").await;
    let events = run(&mut k, "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = texts(&events).iter().flat_map(|t| t.split('\n')).map(str::to_string).collect::<Vec<_>>();
    assert!(lines.iter().any(|l| l.contains("git push origin x") && l.contains("git.push.kind")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("1  ")), "{lines:?}");
    assert!(lines.iter().filter(|l| l.contains("git push origin x")).count() >= 2, "{lines:?}");
    finish(k.front, k.handle).await;
}
