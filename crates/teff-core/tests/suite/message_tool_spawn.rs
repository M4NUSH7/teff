//! `spawn` returns early on an open blocking message and is unchanged without one (phase 15 unit 03, acceptance 8 and 12).

use crate::loop_common;
use crate::subagents_kit as kit;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loop_common::{Env, finish, prompt, run_turn, started, until};
use serde_json::{Value, json};
use teff_core::protocol::{AgentId, Event, Role};
use teff_core::session::Approvals;
use teff_core::subagents::{AgentState, Manager};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};

fn setup(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)','echo(*)','message(*)']\n",
    )
    .unwrap();
}

fn call(id: &str, input: Value) -> Vec<teff_provider::StreamEvent> {
    tool_reply("", &[(id, "message", input)])
}

type Slot = Arc<Mutex<Option<Arc<Manager>>>>;

#[tokio::test]
async fn spawn_returns_early_on_a_question_keeps_the_worker_running_and_yields_once() {
    let env = Env::new();
    setup(&env.home());
    let orch = ScriptedProvider::new(vec![
        kit::spawn_call("s1", vec![kit::agent("implementor", "ask the db question"), kit::agent("explore", "look around")]),
        call("m1", json!({"id": 1, "decision": "answer", "text": "use sqlite"})),
        call("m2", json!({"wait": true})),
        text_reply("done"),
        text_reply("noted"),
    ]);
    let explorer = ScriptedProvider::new(vec![text_reply(&kit::explore_ret("looked around"))]);
    let worker = ScriptedProvider::new(vec![
        call("q1", json!({"kind": "question", "subject": "which db?", "body": "sqlite or postgres"})),
        text_reply(&kit::worker_ret(&[], "used sqlite")),
    ]);
    // The worker's first call is held until the explorer has finished, so the early return counts it.
    let held = kit::Gated::new(worker.clone(), |_| true);
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch.clone()) as _)]),
        (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
        (Role::Implementor, vec![("i", Arc::new(held.clone()) as _)]),
    ]);
    let slot = Slot::default();
    let grab = slot.clone();
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, move |b| {
        *grab.lock().unwrap() = b.get::<Manager>();
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "go").await;
    until(&mut front, |e| matches!(e, Event::SubagentStopped { agent, .. } if agent.0 == "explore-1")).await;
    let manager = slot.lock().unwrap().clone().expect("the manager is bound once a turn has started");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !manager.has_result(&AgentId("explore-1".into())) {
        assert!(Instant::now() < deadline, "the explorer never reached its finished state");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    held.release(2);
    let turn = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(kit::errors(&turn).is_empty(), "{turn:?}");

    let deadline = Instant::now() + Duration::from_secs(10);
    while manager.snapshot().iter().any(|r| r.state.active()) {
        assert!(Instant::now() < deadline, "the worker never finished after the answer");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(manager.snapshot().iter().all(|r| r.state == AgentState::Done), "the worker ran on after the early return");
    let events = run_turn(&mut front, "what came back?").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let second = kit::request_text(&orch.requests()[1]);
    assert!(
        second.contains("paused: 1 agents still running (1 finished). Open messages:\n#1 implementor-1 question (due in "),
        "{second}"
    );
    assert!(second.contains("): which db?") && second.contains("sqlite or postgres"), "{second}");
    assert!(second.contains("Answer with the message tool; use message {\"wait\":true} to wait for the rest."), "{second}");
    assert!(
        kit::request_text(&worker.requests()[1]).contains("answer from orchestrator: use sqlite"),
        "the worker got the answer and went on"
    );
    let last = kit::request_text(orch.requests().last().unwrap());
    assert_eq!(last.matches("paused:").count(), 1, "a message yields once: {last}");
    assert!(last.contains("explore-1 explore ok") && last.contains("implementor-1 implementor ok"), "results arrive later: {last}");
}

#[tokio::test]
async fn spawn_without_messages_returns_exactly_what_it_returned_before() {
    let env = Env::new();
    // the places the scripted reports name
    std::fs::write(env.root.join("a.rs"), "fn a()\n").unwrap();
    setup(&env.home());
    let ret = kit::explore_ret("looked around");
    let orch = ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("explore", "look around")]), text_reply("done")]);
    let explorer = ScriptedProvider::new(vec![text_reply(&ret)]);
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch.clone()) as _)]),
        (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
    ]);
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let last = kit::request_text(orch.requests().last().unwrap());
    let minified = serde_json::from_str::<Value>(&ret).unwrap().to_string();
    assert!(last.contains(&format!("explore-1 explore ok (unverified)\n{minified}")), "{last}");
    assert!(!last.contains("paused:"), "{last}");
}
