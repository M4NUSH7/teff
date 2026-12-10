//! `/direct <prompt>`: a turn without the needs-a-plan question, consumed once; the legacy prefix stays.

use crate::loop_common;
use crate::workflow_kit as kit;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kit::*;
use loop_common::*;
use teff_core::overrides::OverrideGate;
use teff_core::protocol::{Event, FrontEnd, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step};
use teff_core::workflow::DirectTurns;
use teff_gate::ask::Use;

/// A gate that answers "a question" to the needs-a-plan card and counts how often it is asked.
fn counting() -> (Ask, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => {
            counter.fetch_add(1, Ordering::SeqCst);
            choice(0)
        }
        _ => unsure(),
    });
    (ask, asked)
}

fn start(env: &Env, replies: usize, ask: Ask) -> (FrontEnd, teff_core::session::SessionHandle, ScriptedProvider) {
    configure(&env.home(), false, "", None);
    let provider = ScriptedProvider::new((0..replies).map(|_| done("ok")).collect());
    let o = open(&env.home(), &env.root, provider.clone(), ask, vec![], Approvals::DenyAll, |_| {});
    (o.front, o.handle, provider)
}

async fn direct(front: &mut FrontEnd, args: &str) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand {
            name: "direct".into(),
            args: args.into(),
        })
        .await
        .unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. } | Event::Error { .. })).await
}

#[tokio::test]
async fn slash_direct_runs_its_prompt_without_the_question_and_the_next_prompt_asks() {
    let env = Env::new();
    let (ask, asked) = counting();
    let (mut front, handle, provider) = start(&env, 2, ask);
    started(&mut front).await;

    let events = direct(&mut front, "add a flag").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no question for a /direct turn");
    let first = format!("{:?}", provider.requests()[0].messages);
    assert!(first.contains("add a flag") && !first.contains("/direct"), "{first}");

    run_turn(&mut front, "what does main do?").await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the next ordinary prompt asks");
    finish(front, handle).await;
}

#[tokio::test]
async fn empty_args_and_a_queued_prompt_give_errors_and_mark_nothing() {
    let env = Env::new();
    let (ask, asked) = counting();
    configure(&env.home(), false, "", None);
    let provider = ScriptedProvider::steps(vec![Step::Hang(Vec::new()), Step::Respond(done("second done"))]);
    let seen = provider.clone();
    let o = open(&env.home(), &env.root, provider, ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;

    let events = direct(&mut front, "  ").await;
    assert_eq!(errors(&events), ["usage: /direct <prompt>"]);

    // The first turn hangs; the second prompt queues behind it.
    prompt(&mut front, "first").await;
    until(&mut front, |e| matches!(e, Event::TurnStarted { .. })).await;
    prompt(&mut front, "second").await;
    let events = direct(&mut front, "third").await;
    assert_eq!(errors(&events), ["a prompt is already queued; wait for the turn to end"]);

    // Interrupt only once turn 1 is hanging in its first provider request.
    for _ in 0..500 {
        if !seen.requests().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!seen.requests().is_empty(), "turn 1 never reached the provider");
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert_eq!(asked.load(Ordering::SeqCst), 2, "both queued prompts asked: nothing was marked");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_flag_is_consumed_once() {
    let session = SessionId::from("s");
    let other = SessionId::from("t");
    let marks = DirectTurns::default();
    marks.mark(&session);
    assert!(!marks.take(&other));
    assert!(marks.take(&session));
    assert!(!marks.take(&session));

    let env = Env::new();
    let (ask, asked) = counting();
    let (mut front, handle, _) = start(&env, 3, ask);
    started(&mut front).await;
    direct(&mut front, "add a flag").await;
    run_turn(&mut front, "first after").await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    run_turn(&mut front, "second after").await;
    assert_eq!(asked.load(Ordering::SeqCst), 2, "two prompts in a row after one /direct both ask");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_legacy_prefix_still_skips_the_question() {
    let env = Env::new();
    let (ask, asked) = counting();
    let (mut front, handle, provider) = start(&env, 1, ask);
    started(&mut front).await;
    run_turn(&mut front, "!direct add a flag").await;
    finish(front, handle).await;
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    let sent = format!("{:?}", provider.requests()[0].messages);
    assert!(sent.contains("add a flag") && !sent.contains("!direct"), "{sent}");
}

#[tokio::test]
async fn the_user_text_log_holds_the_prompt_of_a_direct_turn() {
    let env = Env::new();
    let (ask, _) = counting();
    configure(&env.home(), false, "", None);
    let slot: Arc<Mutex<Option<Arc<OverrideGate>>>> = Arc::default();
    let into = slot.clone();
    let provider = ScriptedProvider::new(vec![done("ok")]);
    let o = open(&env.home(), &env.root, provider, ask, vec![], Approvals::Interactive, move |b| {
        *into.lock().unwrap() = b.get::<OverrideGate>();
    });
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = started(&mut front).await;
    direct(&mut front, "add a flag").await;
    let gate = slot.lock().unwrap().clone().expect("the override gate is installed");
    let turn: Vec<String> = gate.log().current_turn(Some(&session.0)).into_iter().map(|e| e.text).collect();
    assert_eq!(turn, ["add a flag"]);
    finish(front, handle).await;
}
