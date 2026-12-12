//! The tool loop, the call site, approvals and interrupts.

use crate::loop_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{json, Value};
use teff_core::engine::{CallGuard, TurnIo, WriteCheck};
use teff_core::hooks::{HookDecision, HookKind, HookReply};
use teff_core::protocol::{ApprovalDecision, Event, Op, SessionId, ToolStatus};
use teff_core::session::Approvals;
use teff_core::testing::{
    ScriptedProvider, Step, engine_pair, engine_with, text_reply, tool_reply,
};
use teff_core::tool::{Action, ToolCx};
use teff_provider::{Part, Role as MsgRole};

fn results(m: &teff_provider::Message) -> Vec<(String, String, bool)> {
    m.parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolResult { id, content, is_error } => Some((id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn loop_two_tool_calls_run_in_order_and_come_back_in_one_message() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("a", "echo", json!({"text": "first"})), ("b", "echo", json!({"text": "second"}))],
        ),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ToolStarted { call, .. } => Some(call.0.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["a", "b"]);
    let reqs = script.requests();
    assert_eq!(reqs.len(), 2, "the loop stops on a response without tool calls");
    let tool_msgs: Vec<_> = reqs[1].messages.iter().filter(|m| m.role == MsgRole::Tool).collect();
    assert_eq!(tool_msgs.len(), 1, "one Tool message carries both results");
    let r = results(tool_msgs[0]);
    assert_eq!(r.len(), 2);
    assert_eq!((r[0].0.as_str(), r[1].0.as_str()), ("a", "b"));
    assert!(r[0].1.contains("first") && r[1].1.contains("second"));
}

#[tokio::test]
async fn loop_the_sixty_first_model_call_is_an_error_naming_the_cap() {
    let env = Env::new();
    let steps: Vec<_> = (0..62)
        .map(|i| tool_reply("", &[(&format!("c{i}"), "echo", json!({}))]))
        .collect();
    let script = ScriptedProvider::new(steps);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "spin").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 60);
    let message = events
        .iter()
        .find_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .expect("an error event");
    assert!(message.contains("60"), "{message}");
}

#[tokio::test]
async fn loop_agent_max_turns_replaces_the_sixty_call_cap_for_that_agent_only() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.toml"), "version = 2
[agents.orchestrator]
max_turns = 3
").unwrap();
    let steps: Vec<_> = (0..10)
        .map(|i| tool_reply("", &[(&format!("c{i}"), "echo", json!({}))]))
        .collect();
    let script = ScriptedProvider::new(steps);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "spin").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 3, "the entry's max_turns is the cap");
    let message = events
        .iter()
        .find_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .expect("an error event");
    assert!(message.contains('3') && !message.contains("60"), "{message}");
}

#[tokio::test]
async fn loop_agent_budget_tokens_stops_the_agent_before_its_next_model_call() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.toml"), "version = 2
[agents.orchestrator]
budget_tokens = 1
").unwrap();
    let steps: Vec<_> = (0..5)
        .map(|i| tool_reply("", &[(&format!("c{i}"), "echo", json!({}))]))
        .collect();
    let script = ScriptedProvider::new(steps);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "spin").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 1, "one call spends more than the budget; no second call follows");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Status { verb, target, .. } if verb == "stopped:" && target.contains("budget_tokens")
    )), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "a budget stop is a partial result, not an error");
}

#[tokio::test]
async fn loop_agent_budget_is_the_cap_of_one_run_and_resets_for_the_next() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.toml"), "version = 2
[agents.orchestrator]
budget_tokens = 1
").unwrap();
    let steps: Vec<_> = (0..5)
        .map(|i| tool_reply("", &[(&format!("c{i}"), "echo", json!({}))]))
        .collect();
    let script = ScriptedProvider::new(steps);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "first").await;
    assert_eq!(script.requests().len(), 1);
    let events = run_turn(&mut front, "second").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 2, "the second run makes its own call before the budget stops it");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Status { verb, target, .. } if verb == "stopped:" && target.contains("budget_tokens")
    )), "{events:?}");
}

#[tokio::test]
async fn loop_agent_budget_usd_stops_the_agent_once_the_reported_cost_passes_it() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.toml"), "version = 2
[agents.orchestrator]
budget_usd = 0.01
").unwrap();
    // The scripted usage reports no cost and the test model has no price, so nothing is spent.
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("a", "echo", json!({}))]),
        tool_reply("", &[("b", "echo", json!({}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 3, "an unpriced model never reaches budget_usd");
}

#[tokio::test]
async fn loop_hook_rewrite_is_seen_by_actions_and_call() {
    let env = Env::new();
    let (tool, probe) = ProbeTool::new("probe", true);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("p", "probe", json!({"path": "old"}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
        b.hook(FnHook::new("rewrite", &[HookKind::PreTool], |ev| {
            if ev.tool() == Some("probe") {
                HookReply {
                    input: Some(json!({"path": "new"})),
                    ..Default::default()
                }
            } else {
                HookReply::default()
            }
        }));
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(*probe.actions_inputs.lock().unwrap(), [json!({"path": "new"})]);
    assert_eq!(*probe.call_inputs.lock().unwrap(), [json!({"path": "new"})]);
}

#[tokio::test]
async fn loop_hook_deny_stops_the_call_with_a_denied_event() {
    let env = Env::new();
    let (tool, probe) = ProbeTool::new("probe", true);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("p", "probe", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
        b.hook(FnHook::new("deny", &[HookKind::PreTool], |ev| {
            if ev.tool() == Some("probe") {
                HookReply {
                    decision: Some(HookDecision::Deny),
                    reason: Some("not here".into()),
                    ..Default::default()
                }
            } else {
                HookReply::default()
            }
        }));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Denied { action, reason }
            if reason == "not here; next: change the action the hook named, or ask the user" && action == "{}"
    )), "the action is the tool's target alone, without the tool name");
    let back = script.requests()[1].messages.iter().find(|m| m.role == MsgRole::Tool).cloned().unwrap();
    assert_eq!(
        results(&back)[0].1,
        "denied: not here; next: change the action the hook named, or ask the user"
    );
}

#[tokio::test]
async fn loop_action_ask_forces_a_request_and_allow_always_remembers() {
    let env = Env::new();
    let (mut tool, probe) = ProbeTool::new("probe", true);
    tool.ask = Some("touches secrets".into());
    let policy = Arc::new(CountingPolicy::default());
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("p", "probe", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let p = policy.clone();
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
        b.permissions(p);
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let before = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, call, reason, .. }) = before.last().cloned() else {
        panic!()
    };
    assert_eq!(call.map(|c| c.0), Some("p".to_string()));
    assert_eq!(reason, "touches secrets");
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0, "nothing runs before the answer");
    approve(&mut front, &request, ApprovalDecision::AllowAlways).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    assert_eq!(policy.remembered.load(Ordering::SeqCst), 1);
    let rows = env.db().read(|c| teff_store::rows::tool_calls(c, &session_of(&env))).unwrap();
    assert_eq!(rows[0].approval.as_deref(), Some("allow_always"));
}

fn session_of(env: &Env) -> String {
    env.db()
        .read(|c| {
            let mut stmt = c.prepare("SELECT id FROM sessions")?;
            let id: String = stmt.query_row((), |r| r.get(0))?;
            Ok(id)
        })
        .unwrap()
}

#[tokio::test]
async fn loop_user_denial_gives_the_model_an_error_result() {
    let env = Env::new();
    env.without_plan();
    let (tool, probe) = ProbeTool::new("writer", false);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "writer", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let ev = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, .. }) = ev.last().cloned() else { panic!() };
    approve(&mut front, &request, ApprovalDecision::Deny).await;
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert!(rest.iter().any(|e| matches!(e, Event::Denied { .. })));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    let tool_msg = script.requests()[1].messages.iter().find(|m| m.role == MsgRole::Tool).cloned().unwrap();
    let (_, content, is_error) = results(&tool_msg).remove(0);
    assert!(is_error && content.starts_with("denied: "), "{content}");
}

#[tokio::test]
async fn loop_headless_denies_an_ask() {
    let env = Env::new();
    env.without_plan();
    let (tool, probe) = ProbeTool::new("writer", false);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "writer", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::DenyAll, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })));
    assert!(events.iter().any(
        |e| matches!(e, Event::Denied { reason, .. } if reason == "no one to approve (headless)")
    ));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn loop_unknown_tool_and_bad_input_are_failed_results() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("u", "nope", json!({})), ("v", "echo", json!("not an object"))]),
        text_reply("ok"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(!events.iter().any(|e| matches!(e, Event::ToolStarted { .. })));
    let tool_msg = script.requests()[1].messages.iter().find(|m| m.role == MsgRole::Tool).cloned().unwrap();
    let r = results(&tool_msg);
    assert!(r[0].1.contains("unknown tool") && r[0].2);
    assert!(r[1].1.contains("JSON object") && r[1].2);
}

#[tokio::test]
async fn loop_interrupt_mid_tool_cancels_and_history_stays_valid() {
    let env = Env::new();
    let (mut slow, slow_probe) = ProbeTool::new("slow", true);
    slow.wait_for_cancel = true;
    let (after, after_probe) = ProbeTool::new("after", true);
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("s", "slow", json!({})), ("t", "after", json!({}))],
        ),
        text_reply("recovered"),
    ]);
    let tools = Tools(vec![Arc::new(slow), Arc::new(after)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    until(&mut front, |e| matches!(e, Event::ToolStarted { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(slow_probe.cancel_seen.load(Ordering::SeqCst), "the tool observed cancel");
    assert_eq!(after_probe.calls.load(Ordering::SeqCst), 0);
    assert!(rest.iter().any(|e| matches!(e, Event::ToolFinished { status: ToolStatus::Cancelled, .. })));

    // The next request is accepted by the provider's pairing check.
    run_turn(&mut front, "again").await;
    finish(front, handle).await;
    let reqs = script.requests();
    assert_eq!(reqs.len(), 2);
    let msgs = &reqs[1].messages;
    let tool_msg = msgs.iter().find(|m| m.role == MsgRole::Tool).unwrap();
    let r = results(tool_msg);
    assert_eq!(r.len(), 2, "every call has a result");
    assert_eq!(r[1].1, "cancelled by user");
    teff_core::testing::check_pairing(&msgs[..msgs.len() - 1]).unwrap();
}

#[tokio::test]
async fn loop_approval_waits_while_interrupt_is_still_handled() {
    let env = Env::new();
    env.without_plan();
    let (tool, probe) = ProbeTool::new("writer", false);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "writer", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    run_turn(&mut front, "next").await;
    finish(front, handle).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    let msgs = &script.requests()[1].messages;
    teff_core::testing::check_pairing(&msgs[..msgs.len() - 1]).unwrap();
}

#[tokio::test]
async fn loop_interrupt_while_streaming_keeps_the_partial_text() {
    let env = Env::new();
    let script = ScriptedProvider::steps(vec![
        Step::Hang(vec![teff_provider::StreamEvent::TextDelta("partial".into())]),
        Step::Respond(text_reply("fine")),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    prompt(&mut front, "go").await;
    until(&mut front, |e| matches!(e, Event::Text { text, .. } if text == "partial")).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    run_turn(&mut front, "again").await;
    finish(front, handle).await;
    let second = &script.requests()[1];
    let assistant = second.messages.iter().find(|m| m.role == MsgRole::Assistant).unwrap();
    assert_eq!(assistant.parts, vec![Part::Text("partial".into())]);
}

struct FailCheck(&'static str);

impl WriteCheck for FailCheck {
    fn check<'a>(
        &'a self,
        _tool: &'a str,
        _input: &'a Value,
        _actions: &'a [Action],
        _cx: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err(self.0.to_string()) })
    }
}

struct CountGuard(AtomicUsize);

impl CallGuard for CountGuard {
    fn before_call<'a>(
        &'a self,
        _session: &'a SessionId,
        _io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

struct FailGuard(&'static str);

impl CallGuard for FailGuard {
    fn before_call<'a>(
        &'a self,
        _session: &'a SessionId,
        _io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err(self.0.to_string()) })
    }
}

struct ApproveGuard;

impl CallGuard for ApproveGuard {
    fn before_call<'a>(
        &'a self,
        _session: &'a SessionId,
        io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match io.approve("spend".into(), "over the budget".into()).await {
                ApprovalDecision::Deny => Err("denied".into()),
                _ => Ok(()),
            }
        })
    }
}

#[tokio::test]
async fn loop_write_check_refuses_a_write_before_approval() {
    let env = Env::new();
    env.without_plan();
    let (tool, probe) = ProbeTool::new("writer", false);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "writer", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
        b.write_check(Arc::new(FailCheck("outside write set")));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 0);
    let tool_msg = script.requests()[1].messages.iter().find(|m| m.role == MsgRole::Tool).cloned().unwrap();
    let (_, content, is_error) = results(&tool_msg).remove(0);
    assert!(is_error && content == "gate: outside write set", "{content}");
}

#[tokio::test]
async fn loop_write_check_skips_read_only_tools() {
    let env = Env::new();
    let (tool, probe) = ProbeTool::new("probe", true);
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("p", "probe", json!({}))]),
        text_reply("ok"),
    ]);
    let tools = Tools(vec![Arc::new(tool)]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
        b.write_check(Arc::new(FailCheck("should not run")));
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn loop_call_guard_runs_before_each_model_request() {
    let env = Env::new();
    let guard = Arc::new(CountGuard(AtomicUsize::new(0)));
    let g = guard.clone();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("a", "echo", json!({"text": "x"}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.call_guard(g);
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(guard.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn loop_call_guard_error_ends_the_turn() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("nope")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.call_guard(Arc::new(FailGuard("over budget")));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(events.iter().any(|e| matches!(e, Event::Error { message } if message == "over budget")));
    assert_eq!(script.requests().len(), 0);
}

#[tokio::test]
async fn loop_turn_io_approve_asks_like_turn_approve() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.call_guard(Arc::new(ApproveGuard));
    });
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let before = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, call, action, reason, .. }) = before.last().cloned() else {
        panic!("expected ApprovalRequested");
    };
    assert!(call.is_none());
    assert_eq!(action, "spend");
    assert_eq!(reason, "over the budget");
    approve(&mut front, &request, ApprovalDecision::AllowOnce).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 1);
}

#[tokio::test]
async fn loop_each_request_sets_catalogue_max_output() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(script.requests()[0].max_output, Some(4096));
}
