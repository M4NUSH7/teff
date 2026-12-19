//! `/handoff-next`: the document, the new session row, verification, the old orchestrator's
//! turn and processes, downstream agents that keep running, and a failed verification.

use crate::loop_common;
use crate::subagents_kit as kit;
use crate::orchestrators_kit as okit;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kit::{Fleet, configure, direct_ask, open};
use loop_common::*;
use okit::*;
use teff_core::protocol::{Event, OrchestratorState};
use teff_core::session::Approvals;
use teff_core::subagents::{AgentState, Manager};
use teff_provider::ProviderError;

type ManagerSlot = Arc<Mutex<Option<Arc<Manager>>>>;

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn handoff_next_during_a_long_tool_call_hands_over_and_sweeps_the_old_session() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let router = Router::standard();
    let slow = Slow::new();
    let tools = SlowTools(slow.clone());
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, move |b| {
        b.tools(Arc::new(tools));
    });
    let (mut front, handle) = (o.front, o.handle);
    let (old_session, _) = started(&mut front).await;
    prompt(&mut front, "RUN-SLOW now").await;
    slow.started.acquire().await.unwrap().forget();

    command(&mut front, "handoff-next", "check the loop output").await;
    let events = until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    assert!(error_messages(&events).is_empty(), "{events:?}");

    let seen: Vec<_> = events.iter().filter_map(orchestrators).map(|(l, c)| (states(l), c.to_owned())).collect();
    assert!(seen.iter().any(|(s, _)| s == &[(1, OrchestratorState::HandingOff)]), "{seen:?}");
    assert!(
        seen.iter().any(|(s, c)| s == &[(1, OrchestratorState::HandingOff), (2, OrchestratorState::Verifying)] && c == "orchestrator-1"),
        "{seen:?}"
    );
    assert!(events.iter().any(|e| matches!(e, Event::Status { verb, target, .. } if verb == "verified" && target.starts_with("orchestrator-2: Check the loop output next."))), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::TurnEnded { .. })), "the old turn was cancelled and ended");
    let Some(Event::OrchestratorSwitched { from, to }) = events.last() else { panic!("{events:?}") };
    assert_eq!((from.0.as_str(), to.0.as_str()), ("orchestrator-1", "orchestrator-2"));

    let after = until(&mut front, |e| orchestrators(e).is_some()).await;
    let (list, current) = orchestrators(after.last().unwrap()).unwrap();
    assert_eq!(current, "orchestrator-2");
    assert_eq!(states(list), [(1, OrchestratorState::Stopped), (2, OrchestratorState::Working)]);
    wait_for("the old session's child to be swept", || slow.all_exited()).await;

    // The probe ran on the new agent; its history opens with the handoff.
    let probe = router.orchestrator_requests().into_iter().find(|r| request_text(r).contains(PROBE)).expect("a probe request");
    let history = request_text(&probe);
    assert!(history.contains("You are orchestrator-2 and take over from orchestrator-1"), "{history}");
    assert!(history.contains("check the loop output"), "the note is in the document: {history}");
    assert!(probe.session.as_deref() != Some(old_session.0.as_str()), "the probe is the new session's");

    // The new one answers as the current orchestrator: unwrapped events.
    let turn = run_turn(&mut front, "continue").await;
    assert!(turn.iter().any(|e| matches!(e, Event::TurnStarted { .. })), "{turn:?}");
    assert!(error_messages(&turn).is_empty(), "{turn:?}");
    finish(front, handle).await;

    let db = env.db();
    let rows = kit::rows(&db, "SELECT handoff_from, handoff_doc, role, ended_at IS NOT NULL FROM sessions WHERE handoff_from IS NOT NULL");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][0], old_session.0);
    assert_eq!(rows[0][2], "orchestrator");
    let doc = std::fs::read_to_string(&rows[0][1]).expect("the handoff document exists");
    assert!(doc.contains("check the loop output"), "{doc}");
}

#[tokio::test]
async fn a_subagent_of_the_old_orchestrator_survives_and_reports_to_the_new_one() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let router = Router::standard().holding(|req| !has_tool(req, "spawn") && !system_text(req).contains("Write one paragraph"));
    let manager = ManagerSlot::default();
    let grab = manager.clone();
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, move |b| {
        *grab.lock().unwrap() = b.get::<Manager>();
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "RUN-EXPLORE the parser").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;

    command(&mut front, "handoff-next", "").await;
    let events = until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    assert!(error_messages(&events).is_empty(), "{events:?}");
    let running = manager.lock().unwrap().as_ref().unwrap().snapshot();
    assert!(running.iter().any(|a| a.agent.0 == "explore-1" && a.state == AgentState::Running), "{running:?}");

    router.release(1);
    until(&mut front, |e| matches!(e, Event::SubagentStopped { .. })).await;
    let turn = run_turn(&mut front, "what did it find?").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");
    let request = router.orchestrator_requests().pop().unwrap();
    let text = request_text(&request);
    assert!(text.contains("explore-1") && text.contains("found the parser"), "{text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_failed_verification_keeps_the_old_orchestrator_and_ends_the_new_session() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let router = Router::new(|req| {
        if last_real(req).is_some_and(|m| message_text(m) == PROBE) {
            Reply::Fail(ProviderError::BadRequest { message: "no model today".into() })
        } else {
            standard_answer(req)
        }
    });
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let turn = run_turn(&mut front, "first").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");

    command(&mut front, "handoff-next", "").await;
    let events = until(&mut front, |e| matches!(e, Event::Error { message } if message.to_lowercase().contains("handoff to orchestrator-2 failed"))).await;
    let message = error_messages(&events).pop().unwrap();
    assert!(message.contains("orchestrator-1 continues") && message.contains("no model today"), "{message}");
    assert!(!events.iter().any(|e| matches!(e, Event::OrchestratorSwitched { .. })));
    let after = until(&mut front, |e| orchestrators(e).is_some_and(|(l, _)| l.len() == 1)).await;
    let (list, current) = orchestrators(after.last().unwrap()).unwrap();
    assert_eq!((current, states(list)), ("orchestrator-1", vec![(1, OrchestratorState::Working)]));

    let turn = run_turn(&mut front, "still here?").await;
    assert!(error_messages(&turn).is_empty(), "the old orchestrator works: {turn:?}");
    finish(front, handle).await;

    let rows = kit::rows(&env.db(), "SELECT title, ended_at IS NOT NULL FROM sessions WHERE handoff_from IS NOT NULL");
    assert_eq!(rows, vec![vec!["handoff verification failed".to_string(), "1".to_string()]]);
}

#[tokio::test]
async fn a_second_handoff_is_refused_while_one_is_in_progress() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let router = Router::standard().holding(|req| last_real(req).is_some_and(|m| message_text(m) == PROBE));
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let turn = run_turn(&mut front, "first").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");

    command(&mut front, "handoff-next", "first").await;
    until(&mut front, |e| orchestrators(e).is_some_and(|(l, _)| l.len() == 2)).await;
    command(&mut front, "handoff-next", "second").await;
    until(&mut front, |e| matches!(e, Event::Error { message } if message.contains("already in progress"))).await;
    router.release(1);
    until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    finish(front, handle).await;
}
