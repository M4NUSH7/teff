//! `Event::Activity`: one event per change of phase, never the same phase and detail twice in
//! a row (ADR 0008 A.1).

use crate::loop_common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::json;
use teff_core::agent::AgentSpec;
use teff_core::engine::{CallGuard, EngineError, Pipeline, Turn, TurnIo};
use teff_core::protocol::{ActivityPhase, ApprovalDecision, Event, FrontEnd, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step, engine_pair, engine_with, text_reply, tool_reply, usage};
use teff_core::tool::AgentInfo;
use teff_provider::{ProviderError, StopReason, StreamEvent};

use ActivityPhase::*;

/// Events through `TurnEnded`, answering every approval with `AllowOnce`.
async fn turn_allowing(front: &mut FrontEnd, text: &str) -> Vec<Event> {
    prompt(front, text).await;
    let mut out = Vec::new();
    loop {
        let e = next_event(front).await;
        if let Event::ApprovalRequested { request, .. } = &e {
            approve(front, request, ApprovalDecision::AllowOnce).await;
        }
        let done = matches!(e, Event::TurnEnded { .. });
        out.push(e);
        if done {
            return out;
        }
    }
}

fn activities(events: &[Event]) -> Vec<(ActivityPhase, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Activity { phase, detail } => Some((*phase, detail.clone())),
            _ => None,
        })
        .collect()
}

fn phases(events: &[Event]) -> Vec<ActivityPhase> {
    activities(events).into_iter().map(|(p, _)| p).collect()
}

fn assert_no_repeats(events: &[Event]) {
    let a = activities(events);
    for pair in a.windows(2) {
        assert_ne!(pair[0], pair[1], "the same activity twice in a row: {a:?}");
    }
}

fn position(events: &[Event], f: impl Fn(&Event) -> bool) -> usize {
    events.iter().position(f).expect("event present")
}

#[tokio::test]
async fn loop_activity_text_turn_is_thinking_writing_idle_once_each() {
    let env = Env::new();
    // Reasoning in two pieces, then the answer in three: one event per phase change.
    let reply = vec![
        StreamEvent::ThinkingDelta("hm".into()),
        StreamEvent::ThinkingDelta("m".into()),
        StreamEvent::TextDelta("a".into()),
        StreamEvent::TextDelta("b".into()),
        StreamEvent::TextDelta("c".into()),
        StreamEvent::Usage(usage()),
        StreamEvent::Done {
            stop: StopReason::EndTurn,
            model_served: None,
        },
    ];
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![reply]));
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(phases(&events), [Thinking, Writing, Idle]);
    assert_no_repeats(&events);
    let idle = position(&events, |e| matches!(e, Event::Activity { phase: Idle, .. }));
    let ended = position(&events, |e| matches!(e, Event::TurnEnded { .. }));
    assert_eq!(idle + 1, ended, "Idle comes with TurnEnded");
    let started_at = position(&events, |e| matches!(e, Event::TurnStarted { .. }));
    assert!(started_at < position(&events, |e| matches!(e, Event::Activity { .. })));
}

#[tokio::test]
async fn loop_activity_tools_read_wait_edit_and_work_with_their_target() {
    let env = Env::new();
    env.without_plan();
    std::fs::write(env.root.join("a.rs"), "fn x() {}
").unwrap();
    // The built-in tools, under the default policy: reads run, edit and shell ask.
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("a", "read", json!({"path": "a.rs"})),
                ("b", "search", json!({"pattern": "fn"})),
                ("c", "edit", json!({"path": "a.rs", "old": "x", "new": "y"})),
                ("d", "shell", json!({"command": "echo hi"})),
            ],
        ),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script);
    started(&mut front).await;
    let events = turn_allowing(&mut front, "go").await;
    finish(front, handle).await;
    let target = |t: &str| Some(t.to_string());
    assert_eq!(
        activities(&events),
        [
            (Thinking, None),
            (Reading, target("a.rs")),
            (Reading, target("fn")),
            (Waiting, None),
            (Editing, target("a.rs")),
            (Waiting, None),
            (Working, target("echo hi")),
            (Thinking, None),
            (Writing, None),
            (Idle, None),
        ]
    );
    assert_no_repeats(&events);
    // Waiting comes before the approval request, the tool's phase before its ToolStarted.
    let waiting = position(&events, |e| matches!(e, Event::Activity { phase: Waiting, .. }));
    let asked = position(&events, |e| matches!(e, Event::ApprovalRequested { .. }));
    assert!(waiting < asked);
    let editing = position(&events, |e| matches!(e, Event::Activity { phase: Editing, .. }));
    let edit_started = position(&events, |e| matches!(e, Event::ToolStarted { tool, .. } if tool == "edit"));
    assert!(asked < editing && editing < edit_started);
}

#[tokio::test]
async fn loop_activity_a_provider_retry_is_retrying_then_thinking() {
    let env = Env::new();
    let script = ScriptedProvider::steps(vec![
        Step::Fail(ProviderError::RateLimited {
            reset: Some(SystemTime::now() + Duration::from_secs(60)),
        }),
        Step::Respond(text_reply("ok")),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(phases(&events), [Thinking, Retrying, Thinking, Writing, Idle]);
    assert_no_repeats(&events);
}

/// Emits `Paused` and `Resumed` before the first call, as a budget guard does.
struct PausingGuard;

impl CallGuard for PausingGuard {
    fn before_call<'a>(&'a self, _session: &'a SessionId, io: &'a TurnIo) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            io.emit(Event::Paused {
                reason: "budget".into(),
                until: None,
            })
            .await;
            io.emit(Event::Resumed).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn loop_activity_paused_follows_the_paused_event() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |b| {
        b.call_guard(Arc::new(PausingGuard));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(phases(&events), [Paused, Thinking, Writing, Idle]);
    let paused_event = position(&events, |e| matches!(e, Event::Paused { .. }));
    let paused_activity = position(&events, |e| matches!(e, Event::Activity { phase: Paused, .. }));
    assert_eq!(paused_event + 1, paused_activity);
}

/// Runs a subagent on the session's IO, then the session's own agent.
struct WithSubagent;

impl Pipeline for WithSubagent {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let info = AgentInfo {
                role: teff_core::protocol::Role::Worker,
                depth: 1,
                writes: false,
                mcp: Vec::new(),
                skills: None,
            };
            let spec = AgentSpec {
                role: info.role,
                info,
                session: t.agent().session().clone(),
                agent: Some("sub1".into()),
                write_set: None,
            };
            let prefix = t.agent().context().prefix().clone();
            let mut sub = t.spawn_agent(spec, prefix);
            sub.run("brief".into(), t.io()).await?;
            let (agent, io) = t.split();
            agent.run(prompt, io).await.map(|_| ())
        })
    }
}

#[tokio::test]
async fn loop_activity_a_running_subagent_shows_as_orchestrating() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("looking", &[("s1", "echo", json!({"text": "x"}))]),
        text_reply("sub done"),
        text_reply("main done"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |b| {
        b.pipeline(Arc::new(WithSubagent));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(phases(&events), [Orchestrating, Thinking, Writing, Idle]);
    assert_no_repeats(&events);
}
