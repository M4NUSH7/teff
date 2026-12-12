//! Agents that outlive their orchestrator's turn and can be addressed: detached runs, the
//! inbox, wrapped events and approvals, `Op::AgentPrompt`, `Op::AgentInterrupt`, `/agents`.

use crate::loop_common;
use crate::subagents_kit as kit;

use std::sync::{Arc, Mutex};

use kit::*;
use loop_common::*;
use serde_json::json;
use teff_core::protocol::{ApprovalDecision, Event, Op};
use teff_core::session::Approvals;
use teff_core::subagents::{AgentState, Manager};
use teff_core::testing::{ScriptedProvider, Step, text_reply, tool_reply};

fn unsure_ask() -> Ask {
    direct_ask()
}

type Slot = Arc<Mutex<Option<Arc<Manager>>>>;

fn grab(slot: &Slot) -> impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static {
    let slot = slot.clone();
    move |b| *slot.lock().unwrap() = b.get::<Manager>()
}

/// An op that fails; once its error arrives, every op sent before it has been handled.
async fn barrier(front: &mut teff_core::protocol::FrontEnd) {
    front.ops.send(Op::AgentInterrupt { agent: "barrier-0".into() }).await.unwrap();
    until(front, |e| matches!(e, Event::Error { message } if message.contains("barrier-0"))).await;
}

#[tokio::test]
async fn interrupting_the_turn_leaves_the_agent_running_and_its_result_reaches_the_next_turn() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "find the parser")]),
        text_reply(&explore_ret("found the parser")),
        text_reply("here is what it found"),
    ]);
    let gated = Gated::subagents(script.clone());
    let slot = Slot::default();
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;

    front.ops.send(Op::Interrupt).await.unwrap();
    let ended = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(!lifecycle(&ended).iter().any(|l| l.starts_with("stopped")), "the agent runs on: {ended:?}");

    gated.release(1);
    let after = until(&mut front, |e| matches!(e, Event::Status { verb, .. } if verb == "finished")).await;
    assert!(lifecycle(&after).contains(&"stopped explore-1".to_string()), "{after:?}");
    let target = after.iter().find_map(|e| match e {
        Event::Status { verb, target, .. } if verb == "finished" => Some(target.clone()),
        _ => None,
    });
    assert_eq!(target.as_deref(), Some("explore-1 (result waits for your next prompt)"));

    let events = run_turn(&mut front, "what did it find?").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let history = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(history.contains("cancelled; 1 agents still running - their results come with your next turn"), "{history}");
    assert!(history.contains("explore-1 explore") && history.contains("found the parser"), "{history}");
    assert!(slot.lock().unwrap().as_ref().unwrap().take_unclaimed().is_empty(), "the inbox was handed over");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_message_to_a_running_agent_lands_before_its_next_call_and_snapshot_lists_it_after() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        tool_reply("", &[("e1", "echo", json!({"text": "step one"}))]),
        text_reply(&explore_ret("found")),
        text_reply("done"),
    ]);
    let gated = Gated::subagents(script.clone());
    let slot = Slot::default();
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;

    front.ops.send(Op::AgentPrompt { agent: "explore-1".into(), text: "also read b.rs".into() }).await.unwrap();
    barrier(&mut front).await;
    gated.release(2);
    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(errors(&events).is_empty(), "{events:?}");

    let sub = agent_requests(&script);
    assert_eq!(sub.len(), 2);
    let second = request_text(&sub[1]);
    assert!(second.contains("step one") && second.contains("message from the user: also read b.rs"), "{second}");
    assert_eq!(second.matches("also read b.rs").count(), 1, "queued once, delivered once");
    assert!(second.find("scope: look").unwrap() < second.find("also read b.rs").unwrap(), "after the brief");

    let rows = slot.lock().unwrap().as_ref().unwrap().snapshot();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, AgentState::Done);
    assert!(rows[0].activity.starts_with("echo"), "{:?}", rows[0].activity);
    assert_eq!(rows[0].model.as_deref(), Some("fleet/m"));
    assert!(rows[0].started_ms.is_some() && rows[0].ended_ms >= rows[0].started_ms);
    finish(front, handle).await;
}

#[tokio::test]
async fn interrupting_one_agent_stops_only_that_agent() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "first"), agent("explore", "second")])),
        Step::Hang(vec![]),
        Step::Respond(text_reply(&explore_ret("second is done"))),
        Step::Respond(text_reply("done")),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    let first = until(&mut front, |e| matches!(e, Event::SubagentStopped { ok: true, .. })).await;
    let finished = lifecycle(&first).into_iter().rev().find(|l| l.starts_with("stopped ")).unwrap();
    let finished = finished.trim_start_matches("stopped ").to_string();
    let running = if finished == "explore-1" { "explore-2" } else { "explore-1" };

    front.ops.send(Op::AgentInterrupt { agent: running.into() }).await.unwrap();
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    let stopped = rest.iter().find_map(|e| match e {
        Event::SubagentStopped { agent, ok, summary } => Some((agent.0.clone(), *ok, summary.clone())),
        _ => None,
    });
    assert_eq!(stopped, Some((running.to_string(), false, "interrupted".to_string())));
    assert!(errors(&rest).is_empty(), "{rest:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains(&format!("{running} explore failed")) && last.contains(&format!("{finished} explore ok")), "{last}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_subagent_approval_is_wrapped_and_answered_by_the_ordinary_op() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![writer("worker", "write a.txt", &["a.txt"])]),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "hello\n"}))]),
        text_reply(&worker_ret(&["a.txt"], "wrote it")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::Interactive, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "write a.txt").await;
    let (mut wrapped, mut plain, mut all) = (Vec::new(), 0, Vec::new());
    loop {
        let e = next_event(&mut front).await;
        match &e {
            Event::ApprovalRequested { request, .. } => {
                plain += 1;
                approve(&mut front, request, ApprovalDecision::AllowOnce).await;
            }
            Event::Agent { agent, event } => {
                if let Event::ApprovalRequested { request, action, .. } = &**event {
                    wrapped.push((agent.0.clone(), action.clone()));
                    approve(&mut front, request, ApprovalDecision::AllowOnce).await;
                }
            }
            Event::TurnEnded { .. } => break,
            _ => {}
        }
        all.push(e);
    }
    assert!(errors(&all).is_empty(), "{all:?}");
    assert_eq!(plain, 0, "spawn is allowed by rule; only the worker's write asks");
    assert_eq!(wrapped.len(), 1, "{wrapped:?}");
    assert_eq!(wrapped[0].0, "worker-1");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "hello\n");
    // The agent's own events are wrapped; lifecycle events are not.
    assert!(all.iter().any(|e| matches!(e, Event::Agent { event, .. } if matches!(**event, Event::ToolStarted { .. }))));
    assert!(all.iter().all(|e| !matches!(e, Event::ToolStarted { tool, .. } if tool == "write")));
    assert!(lifecycle(&all).contains(&"started worker-1".to_string()));
    finish(front, handle).await;
}

#[tokio::test]
async fn agents_lists_running_queued_and_role_definitions_and_k_interrupts() {
    // The session installs the skills' role definitions, which answer for every role.
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "first"), agent("worker", "second")])),
        Step::Hang(vec![]),
        Step::Hang(vec![]),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentQueued { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    front.ops.send(Op::SlashCommand { name: "agents".into(), args: String::new() }).await.unwrap();
    let menu = until(&mut front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;
    let Some(Event::Menu { columns, rows, .. }) = menu.last().cloned() else { panic!("{menu:?}") };
    assert_eq!(columns, ["agent", "role", "task", "state", "model", "elapsed"]);
    let cells: Vec<(String, String)> = rows.iter().map(|r| (r.key.clone(), r.cells[3].clone())).collect();
    assert_eq!(&cells[..2], [("agent:explore-1".into(), "running".into()), ("agent:worker-1".into(), "queued".into())]);
    let roles: Vec<_> = cells[2..].iter().map(|(k, s)| (k.as_str(), s.as_str())).collect();
    assert_eq!(
        roles,
        [
            ("role:orchestrator", "role prompts"), ("role:worker", "role prompts"), ("role:implementor", "role prompts"),
            ("role:reviewer", "role prompts"), ("role:utility", "role prompts"),
            ("role:scout", "built-in"), ("role:scribe", "built-in"), ("role:verifier", "built-in"),
        ]
    );

    front
        .ops
        .send(Op::MenuAction { menu: "agents".into(), row: Some("agent:explore-1".into()), key: "k".into(), input: None })
        .await
        .unwrap();
    let after = until(&mut front, |e| matches!(e, Event::SubagentStarted { agent, .. } if agent.0 == "worker-1")).await;
    assert!(lifecycle(&after).contains(&"stopped explore-1".to_string()), "{after:?}");
    assert!(texts(&after).iter().any(|t| t == "interrupted explore-1"), "{after:?}");

    front
        .ops
        .send(Op::MenuAction { menu: "agents".into(), row: Some("role:worker".into()), key: "enter".into(), input: None })
        .await
        .unwrap();
    let printed = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text.contains("You are a worker"))).await;
    assert!(texts(&printed).iter().any(|t| t.starts_with("worker (role prompts)")), "{printed:?}");
    finish(front, handle).await;
}

fn texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_queued_agent_that_was_interrupted_cannot_be_prompted_into_a_run() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "first"), agent("worker", "second")])),
        Step::Hang(vec![]),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentQueued { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    front.ops.send(Op::AgentInterrupt { agent: "worker-1".into() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SubagentStopped { agent, .. } if agent.0 == "worker-1")).await;
    let message = loop {
        front.ops.send(Op::AgentPrompt { agent: "worker-1".into(), text: "start now".into() }).await.unwrap();
        let events = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
        let message = errors(&events).pop().unwrap();
        if message.contains("never started") {
            break message;
        }
        assert!(message.contains("still stopping"), "{message}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(message, "worker-1 never started");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_new_conversation_leaves_running_agents_alone_and_shutdown_stops_them() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "look")])),
        Step::Hang(vec![]),
    ]);
    let slot = Slot::default();
    let o = open(&env.home(), &env.root, Fleet::single(script), unsure_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    let manager = slot.lock().unwrap().clone().unwrap();

    front.ops.send(Op::SlashCommand { name: "clear".into(), args: String::new() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
    barrier(&mut front).await;
    for _ in 0..50 {
        if !manager.snapshot().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let snapshot = manager.snapshot();
    assert!(!snapshot.is_empty(), "expected an agent, snapshot length: {}", snapshot.len());
    assert_eq!(manager.snapshot()[0].state, AgentState::Running, "/clear is not the end of the engine");

    let agent = snapshot[0].agent.clone();
    finish(front, handle).await;
    assert!(
        manager.snapshot().iter().all(|row| row.agent != agent || row.state == AgentState::Interrupted),
        "shutdown stops it"
    );
}

#[tokio::test]
async fn results_collected_before_a_cancel_are_kept_for_the_next_turn() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "first"), agent("explore", "second")]),
        text_reply(&explore_ret("one")),
        text_reply(&explore_ret("two")),
        text_reply("noted"),
    ]);
    let gated = Gated::subagents(script.clone());
    let slot = Slot::default();
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    let mut starts = 0;
    while starts < 2 {
        starts += usize::from(matches!(next_event(&mut front).await, Event::SubagentStarted { .. }));
    }
    gated.release(1);
    until(&mut front, |e| matches!(e, Event::SubagentStopped { ok: true, .. })).await;
    let manager = slot.lock().unwrap().clone().expect("the manager is bound once a turn has started");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !manager.snapshot().iter().any(|r| r.state == AgentState::Done) {
        assert!(std::time::Instant::now() < deadline, "the first agent never reached its finished state");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    gated.release(1);
    until(&mut front, |e| matches!(e, Event::Status { verb, .. } if verb == "finished")).await;

    let events = run_turn(&mut front, "what came back?").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("cancelled; 1 agents still running and 1 already finished"), "{last}");
    assert!(last.contains("explore-1 explore ok") && last.contains("explore-2 explore ok"), "{last}");
    finish(front, handle).await;
}

struct WorkerPrompt;

impl teff_core::subagents::RolePrompts for WorkerPrompt {
    fn prompt(&self, role: teff_core::protocol::Role) -> Option<String> {
        (role == teff_core::protocol::Role::Worker).then(|| "SLOT-WORKER-PROMPT".to_string())
    }

    fn preload(&self, _role: teff_core::protocol::Role) -> Vec<(String, String)> {
        Vec::new()
    }
}

#[tokio::test]
async fn agents_names_the_prompt_slot_as_the_source_when_it_answers() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let dir = env.root.join(".teff").join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("worker.md"), "---\nname: worker\n---\nFILE-WORKER-PROMPT\n").unwrap();
    let o = open(&env.home(), &env.root, Fleet::single(ScriptedProvider::new(vec![])), unsure_ask(), Approvals::DenyAll, |b| {
        b.put(Arc::new(teff_core::subagents::RolePromptsSlot(Arc::new(WorkerPrompt))));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;

    front.ops.send(Op::SlashCommand { name: "agents".into(), args: String::new() }).await.unwrap();
    let menu = until(&mut front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;
    let Some(Event::Menu { rows, .. }) = menu.last().cloned() else { panic!("{menu:?}") };
    let worker = rows.iter().find(|r| r.key == "role:worker").unwrap();
    assert_eq!(worker.cells[3], "role prompts");
    let implementor = rows.iter().find(|r| r.key == "role:implementor").unwrap();
    assert_eq!(implementor.cells[3], "built-in");

    front
        .ops
        .send(Op::MenuAction { menu: "agents".into(), row: Some("role:worker".into()), key: "enter".into(), input: None })
        .await
        .unwrap();
    let printed = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text.contains("SLOT-WORKER-PROMPT"))).await;
    assert!(texts(&printed).iter().any(|t| t.starts_with("worker (role prompts)")), "{printed:?}");
    finish(front, handle).await;
}
