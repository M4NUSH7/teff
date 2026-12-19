//! Switching between orchestrators, wrapped events, `/orchestrator-kill`, and the three
//! commands while a turn runs.

use crate::loop_common;
use crate::subagents_kit as kit;
use crate::orchestrators_kit as okit;

use std::sync::Arc;

use kit::{Fleet, configure, direct_ask, open};
use loop_common::*;
use okit::*;
use teff_core::protocol::{Event, FrontEnd, Op, OrchestratorState};
use teff_core::session::Approvals;

fn engine(env: &Env, router: &Router, slow: Option<&Slow>) -> kit::Opened {
    configure(&env.home(), "manual", "", None);
    let tools = slow.cloned().map(SlowTools);
    open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, move |b| {
        if let Some(tools) = tools {
            b.tools(Arc::new(tools));
        }
    })
}

/// An op that fails; once its error arrives, every op sent before it has been handled.
async fn barrier(front: &mut FrontEnd) -> Vec<Event> {
    front.ops.send(Op::AgentInterrupt { agent: "barrier-0".into() }).await.unwrap();
    until(front, |e| matches!(e, Event::Error { message } if message.contains("barrier-0"))).await
}

/// `/handoff-next`, then through the `Orchestrators` event that follows the switch.
async fn hand_off(front: &mut FrontEnd) -> Vec<Event> {
    let turn = run_turn(front, "first").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");
    command(front, "handoff-next", "").await;
    let mut events = until(front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    events.extend(until(front, |e| orchestrators(e).is_some_and(|(_, c)| c == "orchestrator-2")).await);
    events
}

async fn switched(front: &mut FrontEnd) -> (String, String) {
    let events = until(front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    match events.last() {
        Some(Event::OrchestratorSwitched { from, to }) => (from.0.clone(), to.0.clone()),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn only_the_current_orchestrator_speaks_unwrapped() {
    let env = Env::new();
    let router = Router::standard();
    let o = engine(&env, &router, None);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;

    let events = hand_off(&mut front).await;
    let wrapped: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Agent { agent, event } if agent.0 == "orchestrator-2" => Some(event.as_ref()),
            _ => None,
        })
        .collect();
    assert!(wrapped.iter().any(|e| matches!(e, Event::Text { text, .. } if text.contains("Check the loop output next."))), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Text { text, .. } if text.contains("Check the loop output next."))), "the probe's text is not the current one's");

    let turn = run_turn(&mut front, "go on").await;
    assert!(turn.iter().any(|e| matches!(e, Event::TurnStarted { .. })));
    assert!(turn.iter().any(|e| matches!(e, Event::Usage { .. })));
    assert!(!turn.iter().any(|e| matches!(e, Event::Agent { agent, .. } if agent.0.starts_with("orchestrator"))), "{turn:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn switching_to_a_stopped_orchestrator_makes_it_current_and_stops_the_one_left() {
    let env = Env::new();
    let router = Router::standard();
    let o = engine(&env, &router, None);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    hand_off(&mut front).await;

    command(&mut front, "orchestrator", "").await;
    let listed = barrier(&mut front).await;
    let lines = findings(&listed);
    assert!(lines.iter().any(|l| l.starts_with("1  stopped") && l.ends_with("30m")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("2  working (current)")), "{lines:?}");

    command(&mut front, "orchestrator", "1").await;
    assert_eq!(switched(&mut front).await, ("orchestrator-2".into(), "orchestrator-1".into()));
    let after = until(&mut front, |e| orchestrators(e).is_some()).await;
    let (list, current) = orchestrators(after.last().unwrap()).unwrap();
    assert_eq!(current, "orchestrator-1");
    assert_eq!(states(list), [(1, OrchestratorState::Working), (2, OrchestratorState::Stopped)]);
    let turn = run_turn(&mut front, "back again").await;
    assert!(error_messages(&turn).is_empty(), "the first orchestrator works again: {turn:?}");

    command(&mut front, "orchestrator", "1").await;
    let same = barrier(&mut front).await;
    assert!(!same.iter().any(|e| matches!(e, Event::OrchestratorSwitched { .. } | Event::Orchestrators { .. })), "{same:?}");

    front.ops.send(Op::SwitchOrchestrator { agent: "orchestrator-2".into() }).await.unwrap();
    assert_eq!(switched(&mut front).await, ("orchestrator-1".into(), "orchestrator-2".into()));
    finish(front, handle).await;
}

#[tokio::test]
async fn kill_removes_a_stopped_orchestrator_and_refuses_the_current_one() {
    let env = Env::new();
    let router = Router::standard();
    let o = engine(&env, &router, None);
    let (mut front, handle) = (o.front, o.handle);
    let (first, _) = started(&mut front).await;
    hand_off(&mut front).await;

    command(&mut front, "orchestrator-kill", "").await;
    let listed = findings(&barrier(&mut front).await);
    assert!(listed.iter().any(|l| l.starts_with("1  stopped")), "{listed:?}");
    assert!(!listed.iter().any(|l| l.starts_with("2  ")), "the current one is not a candidate: {listed:?}");

    command(&mut front, "orchestrator-kill", "2").await;
    let refused = error_messages(&barrier(&mut front).await);
    assert!(refused.iter().any(|m| m.contains("use /handoff-next or /quit")), "{refused:?}");
    command(&mut front, "orchestrator-kill", "9").await;
    let unknown = error_messages(&barrier(&mut front).await);
    assert!(unknown.iter().any(|m| m.contains("no orchestrator orchestrator-9")), "{unknown:?}");

    command(&mut front, "orchestrator-kill", "1").await;
    let after = until(&mut front, |e| orchestrators(e).is_some()).await;
    let (list, current) = orchestrators(after.last().unwrap()).unwrap();
    assert_eq!((current, states(list)), ("orchestrator-2", vec![(2, OrchestratorState::Working)]));
    finish(front, handle).await;

    let ended = kit::rows(&env.db(), "SELECT id, ended_at IS NOT NULL FROM sessions WHERE role = 'orchestrator'");
    assert!(ended.iter().all(|r| r[1] == "1"), "{ended:?}");
    assert!(ended.iter().any(|r| r[0] == first.0), "{ended:?}");
}

#[tokio::test]
async fn the_commands_are_listed_and_work_while_a_turn_runs() {
    let env = Env::new();
    let router = Router::standard();
    let slow = Slow::new();
    let o = engine(&env, &router, Some(&slow));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let listing = until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    let Some(Event::CommandList { commands }) = listing.last() else { panic!("{listing:?}") };
    for name in ["handoff-next", "orchestrator", "orchestrator-kill"] {
        assert!(commands.iter().any(|c| c.name == name), "/{name} is in the completion list");
    }
    for name in ["orchestrator", "orchestrator-kill"] {
        let numbers = &commands.iter().find(|c| c.name == name).unwrap().args;
        assert!(numbers.is_empty(), "/{name} has no fixed numbers: the front end lists the existing ones: {numbers:?}");
    }

    for name in ["handoff-next", "orchestrator-kill"] {
        command(&mut front, "help", name).await;
        let help = findings(&barrier(&mut front).await).join("\n");
        assert!(help.contains(name), "/help {name} prints its usage: {help}");
    }

    prompt(&mut front, "RUN-SLOW now").await;
    slow.started.acquire().await.unwrap().forget();
    command(&mut front, "orchestrator", "").await;
    let events = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text.contains("(current)"))).await;
    assert!(!events.iter().any(|e| matches!(e, Event::TurnEnded { .. })), "answered while the turn runs: {events:?}");

    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
}

#[tokio::test]
async fn a_prefix_of_a_host_command_reaches_the_host() {
    let env = Env::new();
    let router = Router::standard();
    let o = engine(&env, &router, None);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let turn = run_turn(&mut front, "first").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");

    command(&mut front, "handoff-n", "").await;
    let events = until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;
    assert!(error_messages(&events).is_empty(), "{events:?}");

    command(&mut front, "orchestrator-k", "1").await;
    let after = until(&mut front, |e| orchestrators(e).is_some_and(|(l, _)| l.len() == 1)).await;
    assert!(error_messages(&after).is_empty(), "{after:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_slow_stop_keeps_the_op_loop_running_and_the_queued_prompt_moves_to_the_new_current() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let router = Router::standard();
    let stuck = Stuck::new();
    let tools = StuckTools(stuck.clone());
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, move |b| {
        b.tools(Arc::new(tools));
    });
    let (mut front, handle) = (o.front, o.handle);
    let (first, _) = started(&mut front).await;
    hand_off(&mut front).await;
    command(&mut front, "orchestrator", "1").await;
    until(&mut front, |e| matches!(e, Event::OrchestratorSwitched { .. })).await;

    prompt(&mut front, "RUN-STUCK now").await;
    stuck.entered.acquire().await.unwrap().forget();
    prompt(&mut front, "second thought").await;
    command(&mut front, "orchestrator", "2").await;

    // The cancelled turn takes the agent loop's grace to end; the loop answers ops meanwhile.
    let during = barrier(&mut front).await;
    assert!(!during.iter().any(|e| matches!(e, Event::OrchestratorSwitched { .. })), "the stop is still running: {during:?}");
    let events = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text.contains("prompt moved to"))).await;
    assert!(events.iter().any(|e| matches!(e, Event::OrchestratorSwitched { .. })), "{events:?}");
    assert!(findings(&events).contains(&"prompt moved to orchestrator-2".to_owned()), "{events:?}");

    // The moved prompt runs on the orchestrator that is current after the stop.
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    let moved = router
        .orchestrator_requests()
        .into_iter()
        .find(|r| request_text(r).contains("second thought"))
        .expect("the queued prompt reached the model");
    assert_ne!(moved.session.as_deref(), Some(first.0.as_str()), "it ran on the new current, not the stopped one");
    finish(front, handle).await;
}
