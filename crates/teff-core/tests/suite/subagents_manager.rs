//! The manager through the engine: the cap, depth 1, hooks and events, transcript isolation,
//! the store rows, retries, and the independent reviewer.

use crate::loop_common;
use crate::subagents_kit as kit;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::models::{AgentModels, Models, PickError, Picked};
use teff_core::protocol::{ApprovalDecision, Event, Op, Role};
use teff_core::session::Approvals;
use teff_core::subagents::{RolePrompts, RolePromptsSlot};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::tool::WriteSet;
use teff_gate::ask::Use;
use teff_provider::fallback::ModelKey;
use teff_provider::{ChatRequest, EventStream, Provider, ProviderError, Usage};
use teff_store::rows;

fn unsure_ask() -> Ask {
    direct_ask()
}

fn started_count(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::SubagentStarted { .. })).count()
}

fn queued_count(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::SubagentQueued { .. })).count()
}

#[tokio::test]
async fn a_fourth_spawn_queues_and_starts_when_one_stops() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 3\n", None);
    let mut steps = vec![spawn_call("s1", (1..=4).map(|i| agent("explore", &format!("look at area {i}"))).collect())];
    steps.extend((0..4).map(|i| text_reply(&explore_ret(&format!("found {i}")))));
    steps.push(text_reply("all four are back"));
    let script = ScriptedProvider::new(steps);
    let gated = Gated::subagents(script.clone());
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore four areas").await;

    let mut seen = Vec::new();
    while !(started_count(&seen) == 3 && queued_count(&seen) == 1) {
        seen.push(next_event(&mut front).await);
        assert!(errors(&seen).is_empty(), "{seen:?}");
    }
    let queued = lifecycle(&seen).into_iter().find(|l| l.starts_with("queued ")).unwrap();
    let queued = queued.trim_start_matches("queued ").to_string();
    assert!(!lifecycle(&seen).contains(&format!("started {queued}")), "{seen:?}");

    gated.release(1);
    let more = until(&mut front, |e| matches!(e, Event::SubagentStarted { agent, .. } if agent.0 == queued)).await;
    let order = lifecycle(&more);
    let stopped = order.iter().position(|l| l.starts_with("stopped ")).expect("one agent stopped first");
    assert!(stopped < order.len() - 1, "the fourth starts after a stop: {order:?}");

    gated.release(3);
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(errors(&rest).is_empty(), "{rest:?}");
    let last = orchestrator_requests(&script).pop().unwrap();
    let text = request_text(&last);
    for i in 1..=4 {
        assert!(text.contains(&format!("explore-{i} explore")), "{text}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn a_subagent_has_no_spawn_tool_and_the_orchestrator_has() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        text_reply(&explore_ret("found")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "explore").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let sub = agent_requests(&script);
    assert_eq!(sub.len(), 1, "{}", request_text(&orchestrator_requests(&script).pop().unwrap()));
    let names: Vec<_> = sub[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(!names.is_empty() && !names.contains(&"spawn"), "{names:?}");
    assert!(names.contains(&"read"), "{names:?}");
    let orchestrator = orchestrator_requests(&script);
    assert_eq!(orchestrator.len(), 2);
    finish(front, handle).await;
}

#[tokio::test]
async fn hooks_and_events_run_queued_start_hook_started_stop_hook_stopped() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "first"), agent("explore", "second")]),
        text_reply(&explore_ret("one")),
        text_reply(&explore_ret("two")),
        text_reply("done"),
    ]);
    let gated = Gated::subagents(script.clone());
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = log.clone();
    let hook = FnHook::new("log", &[HookKind::SubagentStart, HookKind::SubagentStop], move |ev| {
        match ev {
            HookEvent::SubagentStart { agent, .. } => sink.lock().unwrap().push(format!("start {}", agent.0)),
            HookEvent::SubagentStop { agent, .. } => sink.lock().unwrap().push(format!("stop {}", agent.0)),
            _ => {}
        }
        HookReply::default()
    });
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::DenyAll, move |b| {
        b.hook(hook);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "two agents").await;

    let has = |entry: &str| log.lock().unwrap().iter().any(|l| l == entry);
    let mut released = 0;
    let mut stopped = Vec::new();
    loop {
        match next_event(&mut front).await {
            Event::SubagentQueued { agent, .. } => assert!(!has(&format!("start {}", agent.0)), "queued before its start hook"),
            Event::SubagentStarted { agent, .. } => {
                assert!(has(&format!("start {}", agent.0)), "start hook before started");
                assert!(!has(&format!("stop {}", agent.0)));
                if agent.0 == "explore-2" {
                    assert!(has("stop explore-1") && stopped == ["explore-1"], "the second starts after the first stops");
                }
                if released < 2 {
                    released += 1;
                    gated.release(1);
                }
            }
            Event::SubagentStopped { agent, .. } => {
                assert!(has(&format!("stop {}", agent.0)), "stop hook before stopped");
                stopped.push(agent.0.clone());
            }
            Event::TurnEnded { .. } => break,
            Event::Error { message } => panic!("{message}"),
            _ => {}
        }
    }
    assert_eq!(stopped, ["explore-1", "explore-2"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_orchestrator_sees_the_return_and_none_of_the_subagent_transcript() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "find the parser")]),
        tool_reply("MARKER-NARRATION", &[("e1", "echo", json!({"text": "MARKER-SECRET"}))]),
        text_reply(&explore_ret("found the parser")),
        text_reply("all done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "explore").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("\"summary\":\"found the parser\""), "{last}");
    assert!(!last.contains("MARKER-SECRET") && !last.contains("MARKER-NARRATION"), "{last}");

    let db = env.db();
    let parent = read_session(&db, &session);
    assert!(parent.iter().all(|m| !format!("{m:?}").contains("MARKER")));
    let child = rows(&db, "SELECT id FROM sessions WHERE parent_id IS NOT NULL");
    assert_eq!(child.len(), 1);
    let sub = read_session(&db, &child[0][0].clone().into());
    assert!(sub.iter().any(|m| format!("{m:?}").contains("MARKER-SECRET")));
}

#[tokio::test]
async fn each_subagent_has_a_session_row_and_a_run_row() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "find the parser")]),
        text_reply(&explore_ret("found the parser")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "explore").await;
    finish(front, handle).await;

    let db = env.db();
    let sessions = rows(&db, "SELECT parent_id, role, agent_name, provider, model, mode FROM sessions WHERE parent_id IS NOT NULL");
    assert_eq!(sessions, vec![vec![session.0.clone(), "worker".into(), "explore-1".into(), "fleet".into(), "m".into(), "manual".into()]]);
    let run = rows(
        &db,
        "SELECT agent_id, parent_session, turn, role, task_id, substr(brief, 1, 7), brief_tokens < 500, ret_tokens > 0, ok, verified,
           started_at IS NOT NULL, ended_at IS NOT NULL, session_id = (SELECT id FROM sessions WHERE agent_name = 'explore-1')
         FROM subagent_runs",
    );
    assert_eq!(
        run,
        vec![vec![
            "explore-1".into(), session.0.clone(), "1".into(), "explore".into(), "NULL".into(), "scope: ".into(),
            "1".into(), "1".into(), "1".into(), "0".into(), "1".into(), "1".into(), "1".into(),
        ]]
    );
    let ret = rows(&db, "SELECT ret FROM subagent_runs");
    assert!(ret[0][0].contains("found the parser"));
}

#[tokio::test]
async fn the_retry_names_the_allowed_fields() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        text_reply("here is some prose"),
        text_reply(&explore_ret("fixed")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "explore").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let requests = agent_requests(&script);
    let texts: Vec<String> = requests[1].messages.iter().map(|m| m.parts.iter().filter_map(|p| match p { teff_provider::Part::Text(t) => Some(t.as_str()), _ => None }).collect::<Vec<_>>().join("\n")).collect();
    let retry = texts.iter().find(|t| t.contains("your reply was not valid")).expect("the retry message is in the request");
    assert!(retry.contains("snippets"), "{retry}");
}

#[tokio::test]
async fn an_invalid_reply_gets_one_retry_and_a_second_failure_is_reported() {
    for (second, ok) in [(explore_ret("fixed"), true), ("still not json".to_string(), false)] {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let script = ScriptedProvider::new(vec![
            spawn_call("s1", vec![agent("explore", "look")]),
            text_reply("here is some prose"),
            text_reply(&second),
            text_reply("done"),
        ]);
        let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "explore").await;
        assert!(errors(&events).is_empty(), "{events:?}");
        finish(front, handle).await;

        let sub = agent_requests(&script);
        assert_eq!(sub.len(), 2, "one retry, no more");
        let retry = request_text(&sub[1]);
        assert!(retry.contains("your reply was not valid: not a JSON object"), "{retry}");
        assert!(retry.contains("reply with the JSON only"), "{retry}");
        let stopped = events
            .iter()
            .find_map(|e| match e {
                Event::SubagentStopped { ok, summary, .. } => Some((*ok, summary.clone())),
                _ => None,
            })
            .unwrap();
        assert_eq!(stopped.0, ok);
        if !ok {
            assert!(stopped.1.starts_with("invalid return: "), "{stopped:?}");
            let last = request_text(&orchestrator_requests(&script).pop().unwrap());
            assert!(last.contains("explore-1 explore failed") && last.contains("invalid return"), "{last}");
            assert_eq!(rows(&env.db(), "SELECT ok, ret FROM subagent_runs"), vec![vec!["0".to_string(), "NULL".to_string()]]);
        }
    }
}

#[tokio::test]
async fn the_reviewer_uses_a_model_the_writer_did_not() {
    for (independent, reviewer_model) in [(true, "rb"), (false, "ra")] {
        let env = Env::new();
        configure(&env.home(), "manual", "", Some(json!({"review": {"independent_model": independent}})));
        let orchestrator = ScriptedProvider::new(vec![
            spawn_call("s1", vec![writer("worker", "change a", &["a.txt"])]),
            spawn_call("s2", vec![agent("reviewer", "review a.txt")]),
            text_reply("done"),
        ]);
        let writer_a = ScriptedProvider::new(vec![text_reply(&worker_ret(&["a.txt"], "changed"))]);
        let reviewer_a = ScriptedProvider::new(vec![text_reply(&reviewer_ret(true, &[]))]);
        let reviewer_b = ScriptedProvider::new(vec![text_reply(&reviewer_ret(true, &[]))]);
        let fleet = Fleet::with(vec![
            (Role::Orchestrator, vec![("m0", Arc::new(orchestrator.clone()) as _)]),
            (Role::Worker, vec![("ra", Arc::new(writer_a.clone()) as _)]),
            (Role::Reviewer, vec![("ra", Arc::new(reviewer_a.clone()) as _), ("rb", Arc::new(reviewer_b.clone()) as _)]),
        ]);
        let o = open(&env.home(), &env.root, fleet.clone(), unsure_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "change and review").await;
        assert!(errors(&events).is_empty(), "{events:?}");
        finish(front, handle).await;

        assert_eq!(writer_a.requests().len(), 1);
        assert_eq!(reviewer_a.requests().len(), usize::from(reviewer_model == "ra"), "independent={independent}");
        assert_eq!(reviewer_b.requests().len(), usize::from(reviewer_model == "rb"), "independent={independent}");
        assert_eq!(fleet.models_used(Role::Reviewer), [reviewer_model]);
        let used = rows(&env.db(), "SELECT model FROM sessions WHERE agent_name = 'reviewer-1'");
        assert_eq!(used, vec![vec![reviewer_model.to_string()]]);
    }
}

#[tokio::test]
async fn the_cap_reads_the_config_and_a_follow_up_to_a_finished_agent_runs() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        text_reply(&explore_ret("first answer")),
        text_reply("done"),
        text_reply(&explore_ret("updated answer")),
        text_reply("noted"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "explore").await;

    front.ops.send(Op::AgentPrompt { agent: "explore-1".into(), text: "also look at b.rs".into() }).await.unwrap();
    let follow = until(&mut front, |e| matches!(e, Event::Status { verb, .. } if verb == "finished")).await;
    assert!(follow.iter().any(|e| matches!(e, Event::Agent { agent, .. } if agent.0 == "explore-1")), "{follow:?}");
    assert!(errors(&follow).is_empty(), "{follow:?}");
    let sub = agent_requests(&script);
    assert_eq!(sub.len(), 2);
    assert!(request_text(&sub[1]).contains("message from the user: also look at b.rs"));

    let events = run_turn(&mut front, "what did it find?").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("updated answer"), "{last}");
    finish(front, handle).await;
    assert!(rows(&env.db(), "SELECT ret FROM subagent_runs")[0][0].contains("updated answer"));

    let missing = {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let o = open(&env.home(), &env.root, Fleet::single(ScriptedProvider::new(vec![])), unsure_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        front.ops.send(Op::AgentPrompt { agent: "nobody-1".into(), text: "hi".into() }).await.unwrap();
        front.ops.send(Op::AgentInterrupt { agent: "nobody-1".into() }).await.unwrap();
        let events = until(&mut front, |e| matches!(e, Event::Error { message } if message.contains("no running agent"))).await;
        finish(front, handle).await;
        errors(&events)
    };
    assert!(missing.iter().any(|m| m.contains("no agent nobody-1")), "{missing:?}");
}

#[tokio::test]
async fn overlapping_write_sets_run_one_after_another_even_under_the_cap() {
    for (second, overlap) in [("src/a.rs", true), ("docs/", false)] {
        let env = Env::new();
        configure(&env.home(), "manual", "[subagents]
max = 3
", None);
        let script = ScriptedProvider::new(vec![
            spawn_call("s1", vec![writer("worker", "first", &["src/"]), writer("worker", "second", &[second])]),
            text_reply(&worker_ret(&[], "one")),
            text_reply(&worker_ret(&[], "two")),
            text_reply("done"),
        ]);
        let gated = Gated::subagents(script.clone());
        let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), direct_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        prompt(&mut front, "two writers").await;
        let mut seen = Vec::new();
        let wanted = if overlap { (1, 1) } else { (2, 0) };
        while !(started_count(&seen) == wanted.0 && queued_count(&seen) == wanted.1) {
            seen.push(next_event(&mut front).await);
        }
        if overlap {
            gated.release(1);
            let more = until(&mut front, |e| matches!(e, Event::SubagentStarted { agent, .. } if agent.0 == "worker-2")).await;
            let order = lifecycle(&more);
            assert!(order.contains(&"stopped worker-1".to_string()), "the second starts after the first stops: {order:?}");
            gated.release(1);
        } else {
            gated.release(2);
        }
        let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
        assert!(errors(&rest).is_empty(), "{rest:?}");
        finish(front, handle).await;
    }
}

struct Prompts;

impl RolePrompts for Prompts {
    fn prompt(&self, role: Role) -> Option<String> {
        (role == Role::Worker).then(|| "CUSTOM-WORKER-PROMPT".to_string())
    }

    fn preload(&self, role: Role) -> Vec<(String, String)> {
        if role == Role::Worker { vec![("parsing".into(), "PRELOADED-SKILL-BODY".into())] } else { Vec::new() }
    }
}

/// A slot that answers for no role, in place of the one the session's skills install.
struct NoPrompts;

impl RolePrompts for NoPrompts {
    fn prompt(&self, _role: Role) -> Option<String> {
        None
    }

    fn preload(&self, _role: Role) -> Vec<(String, String)> {
        Vec::new()
    }
}

fn system_text(req: &teff_provider::ChatRequest) -> String {
    req.system
        .iter()
        .filter_map(|p| match p {
            teff_provider::Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("
")
}

#[tokio::test]
async fn the_project_block_carries_the_role_prompt_from_the_slot_or_the_built_in_line() {
    for with_slot in [false, true] {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let script = ScriptedProvider::new(vec![
            spawn_call("s1", vec![agent("explore", "look")]),
            text_reply(&explore_ret("found")),
            text_reply("done"),
        ]);
        let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, move |b| {
            if with_slot {
                b.put(Arc::new(RolePromptsSlot(Arc::new(Prompts))));
            } else {
                b.put(Arc::new(RolePromptsSlot(Arc::new(NoPrompts))));
            }
        });
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "explore").await;
        assert!(errors(&events).is_empty(), "{events:?}");
        finish(front, handle).await;

        let system = system_text(&agent_requests(&script)[0]);
        let orchestrator = system_text(&orchestrator_requests(&script)[0]);
        assert!(!orchestrator.contains("You are an explorer") && !orchestrator.contains("CUSTOM-WORKER-PROMPT"));
        if with_slot {
            assert!(system.contains("CUSTOM-WORKER-PROMPT") && system.contains("# skill parsing
PRELOADED-SKILL-BODY"), "{system}");
            assert!(!system.contains("You are an explorer"));
            assert!(system.find("CUSTOM-WORKER-PROMPT").unwrap() < system.find("PRELOADED-SKILL-BODY").unwrap());
        } else {
            assert!(system.contains("You are an explorer"), "no slot: the built-in line: {system}");
            assert!(!system.contains("CUSTOM-WORKER-PROMPT"));
        }
    }
}

type Slot = Arc<Mutex<Option<Arc<teff_core::subagents::Manager>>>>;

fn grab(slot: &Slot) -> impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static {
    let slot = slot.clone();
    move |b| *slot.lock().unwrap() = b.get::<teff_core::subagents::Manager>()
}

#[tokio::test]
async fn a_follow_up_holds_the_lease_waits_for_a_permit_and_reports_its_lifecycle() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![writer("worker", "write a.txt", &["a.txt"])]),
        text_reply(&worker_ret(&[], "waiting for the go-ahead")),
        text_reply("done"),
        spawn_call("s2", vec![agent("explore", "look")]),
        text_reply(&explore_ret("looked")),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "hello\n"}))]),
        text_reply(&worker_ret(&["a.txt"], "wrote it")),
    ]);
    let gated = Gated::subagents(script.clone());
    let o = open(&env.home(), &env.root, Fleet::single(gated.clone()), unsure_ask(), Approvals::Interactive, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "start").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { .. })).await;
    gated.release(1);
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    prompt(&mut front, "look around").await;
    until(&mut front, |e| matches!(e, Event::SubagentStarted { agent, .. } if agent.0 == "explore-1")).await;
    // The explorer's request is on the wire before the interrupt, so the count below is exact under load.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while agent_requests(&script).len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the explorer sent its request");
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    front.ops.send(Op::AgentPrompt { agent: "worker-1".into(), text: "write a.txt now".into() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SubagentQueued { agent, .. } if agent.0 == "worker-1")).await;
    assert_eq!(agent_requests(&script).len(), 2, "no model call before the permit");
    gated.release(3);
    let mut seen = Vec::new();
    loop {
        let e = next_event(&mut front).await;
        match &e {
            Event::Agent { event, .. } => {
                if let Event::ApprovalRequested { request, .. } = &**event {
                    approve(&mut front, request, ApprovalDecision::AllowOnce).await;
                }
            }
            Event::Status { verb, target, .. } if verb == "finished" && target.starts_with("worker-1") => break,
            _ => {}
        }
        seen.push(e);
    }
    assert!(errors(&seen).is_empty(), "{seen:?}");
    let order = lifecycle(&seen);
    let at = |entry: &str| order.iter().position(|l| l == entry).unwrap_or_else(|| panic!("{entry} in {order:?}"));
    assert!(at("stopped explore-1") < at("started worker-1") && at("started worker-1") < at("stopped worker-1"), "{order:?}");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "hello\n");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_follow_up_return_is_checked_again_and_the_flag_follows_the_new_answer() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::ReturnValid => noul(count.fetch_add(1, Ordering::SeqCst) == 0),
        Use::NeedsPlan => choice(0),
        _ => unsure(),
    });
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("worker", "do it")]),
        text_reply(&worker_ret(&[], "first")),
        text_reply("done"),
        text_reply(&worker_ret(&[], "second")),
        text_reply("noted"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), ask, Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;

    front.ops.send(Op::AgentPrompt { agent: "worker-1".into(), text: "redo it".into() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::Status { verb, .. } if verb == "finished")).await;
    let events = run_turn(&mut front, "what now?").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("worker-1 worker ok (unverified)") && last.contains("second"), "{last}");
    assert_eq!(asked.load(Ordering::SeqCst), 2, "the follow-up return was checked too");
    finish(front, handle).await;
    assert_eq!(rows(&env.db(), "SELECT verified FROM subagent_runs"), vec![vec!["0".to_string()]]);
}

struct PanicProvider;

impl Provider for PanicProvider {
    fn id(&self) -> &str {
        "panic"
    }

    fn stream<'a>(&'a self, _req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        panic!("the model call panicked")
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(vec!["panic".to_string()]) })
    }
}

#[tokio::test]
async fn a_panic_in_an_agent_run_does_not_leak_its_lease() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![spawn_call("s1", vec![writer("worker", "write a.txt", &["a.txt"])]), text_reply("done")]);
    let fleet = Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(script) as _)]),
        (Role::Worker, vec![("w", Arc::new(PanicProvider) as _)]),
    ]);
    let slot = Slot::default();
    let o = open(&env.home(), &env.root, fleet, unsure_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "write it").await;
    let manager = slot.lock().unwrap().clone().unwrap();
    let probe = WriteSet { entries: vec!["a.txt".to_string()] };
    assert!(manager.leases().try_acquire(&"probe-1".into(), &probe), "the panicked agent's lease is free");
    finish(front, handle).await;
}

fn fake_run(db: &teff_store::Db, parent: &str, agent_id: &str, agent_session: &str) {
    let session = |id: &str, name: Option<&str>| rows::Session {
        id: id.into(),
        parent_id: None,
        role: "worker".into(),
        agent_name: name.map(String::from),
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 1,
        updated_at: 1,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    };
    let (parent_row, agent_row) = (session(parent, None), session(agent_session, Some("other")));
    let (parent, agent_id, agent_session) = (parent.to_string(), agent_id.to_string(), agent_session.to_string());
    db.submit(move |tx| {
        if rows::session(tx, &parent_row.id)?.is_none() {
            rows::insert_session(tx, &parent_row)?;
        }
        rows::insert_session(tx, &agent_row)?;
        tx.execute(
            "INSERT INTO subagent_runs (agent_id, session_id, parent_session, turn, role, brief, brief_tokens)
             VALUES (?1, ?2, ?3, 0, 'explore', 'b', 1)",
            (agent_id, agent_session, parent),
        )?;
        Ok(())
    });
    db.flush().unwrap();
}

#[tokio::test]
async fn an_agent_id_another_process_used_does_not_stop_this_one_from_being_recorded() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        text_reply(&explore_ret("found")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script), unsure_ask(), Approvals::DenyAll, |b| {
        fake_run(b.db().unwrap(), "other-process", "explore-1", "other-agent-session");
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
    let db = env.db();
    assert_eq!(rows(&db, "SELECT count(*) FROM sessions WHERE agent_name = 'explore-1'"), vec![vec!["1".to_string()]]);
    let runs = rows(&db, "SELECT parent_session = 'other-process', ok FROM subagent_runs WHERE agent_id = 'explore-1' ORDER BY 1");
    assert_eq!(runs, vec![vec!["0".to_string(), "1".to_string()], vec!["1".to_string(), "NULL".to_string()]], "{runs:?}");
}

#[tokio::test]
async fn a_failed_run_insert_is_reported_not_swallowed() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "look")]),
        text_reply(&explore_ret("found")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script), unsure_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = started(&mut front).await;
    fake_run(&env.db(), &session.0, "explore-1", "taken-session");
    let events = run_turn(&mut front, "go").await;
    let wrapped: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::Agent { event, .. } => match &**event {
                Event::Error { message } => Some(message.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(wrapped.iter().any(|m| m.starts_with("explore-1 was not recorded")), "{wrapped:?}");
    finish(front, handle).await;
    let logged = rows(&env.db(), "SELECT message FROM errors WHERE kind = 'store'");
    assert!(logged.iter().any(|r| r[0].starts_with("explore-1 was not recorded")), "{logged:?}");
}

/// A slot with a worker prompt and preload of its own, and bodies for the skills an entry names.
struct Skilled;

impl RolePrompts for Skilled {
    fn prompt(&self, role: Role) -> Option<String> {
        (role == Role::Worker).then(|| "SLOT-WORKER-PROMPT".to_string())
    }

    fn preload(&self, role: Role) -> Vec<(String, String)> {
        if role == Role::Worker { vec![("pre".into(), "PRE-BODY".into())] } else { Vec::new() }
    }

    fn skill_bodies(&self, names: &[String]) -> Vec<(String, String)> {
        names.iter().map(|n| (n.clone(), format!("{}-BODY", n.to_uppercase()))).collect()
    }
}

const DOCS_ENTRY: &str = "version = 2\n[agents.docs-writer]\nbase = \"worker\"\nprompt = \"docs-prompt.md\"\nskills = [\"style\"]\nmodels = [\"fleet/docs\"]\neffort = \"high\"\n";

#[tokio::test]
async fn an_entry_prompt_file_and_skills_replace_the_role_ones_and_a_plain_worker_is_unchanged() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    std::fs::write(env.home().join("workflow.toml"), format!("{DOCS_ENTRY}[agents.orchestrator]\nmay_spawn = [\"worker\", \"docs-writer\"]\n")).unwrap();
    std::fs::write(env.root.join("docs-prompt.md"), "---\nrole: x\n---\nWRITE ONLY DOCS\n").unwrap();
    let script = ScriptedProvider::new(vec![
        spawn_call(
            "s1",
            vec![
                json!({"agent": "docs-writer", "goal": "write", "context": [], "write_set": ["docs/a.md"]}),
                writer("worker", "edit", &["src/a.rs"]),
            ],
        ),
        text_reply(&worker_ret(&["docs/a.md"], "written")),
        text_reply(&worker_ret(&["src/a.rs"], "edited")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |b| {
        b.put(Arc::new(RolePromptsSlot(Arc::new(Skilled))));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let systems: Vec<String> = agent_requests(&script).iter().map(system_text).collect();
    assert_eq!(systems.len(), 2, "{systems:?}");
    let docs = systems.iter().find(|s| s.contains("WRITE ONLY DOCS")).expect("the entry's prompt file is used");
    assert!(docs.contains("# skill style\nSTYLE-BODY"), "{docs}");
    assert!(!docs.contains("SLOT-WORKER-PROMPT") && !docs.contains("PRE-BODY"), "the role prompt and preload give way: {docs}");
    let plain = systems.iter().find(|s| s.contains("SLOT-WORKER-PROMPT")).expect("a plain worker keeps the role prompt");
    assert!(plain.contains("# skill pre\nPRE-BODY") && !plain.contains("WRITE ONLY DOCS") && !plain.contains("STYLE-BODY"), "{plain}");
}

#[tokio::test]
async fn an_entry_whose_prompt_file_is_missing_fails_the_spawn_and_names_the_key() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    std::fs::write(env.home().join("workflow.toml"), format!("{DOCS_ENTRY}[agents.orchestrator]\nmay_spawn = [\"docs-writer\"]\n")).unwrap();
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![json!({"agent": "docs-writer", "goal": "write", "context": [], "write_set": ["docs/a.md"]})]),
        text_reply("giving up"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    assert!(lifecycle(&events).is_empty(), "no agent started: {events:?}");
    assert_eq!(agent_requests(&script).len(), 0);
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("docs-writer-0 docs-writer failed") && last.contains("agents.docs-writer.prompt: cannot read"), "{last}");
}

#[tokio::test]
async fn an_entry_prompt_outside_the_project_and_the_home_fails_the_spawn_and_names_the_key() {
    for (n, prompt) in [("rel", "../escape.md".to_string()), ("abs", String::new())] {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let outside = env.tmp.path().join("escape.md");
        std::fs::write(&outside, "LEAKED PROMPT\n").unwrap();
        let path = if n == "abs" { outside.to_string_lossy().into_owned() } else { prompt };
        let entry = format!("version = 2\n[agents.docs-writer]\nbase = \"worker\"\nprompt = '{path}'\n[agents.orchestrator]\nmay_spawn = [\"docs-writer\"]\n");
        std::fs::write(env.home().join("workflow.toml"), entry).unwrap();
        let script = ScriptedProvider::new(vec![
            spawn_call("s1", vec![json!({"agent": "docs-writer", "goal": "write", "context": [], "write_set": ["docs/a.md"]})]),
            text_reply("giving up"),
        ]);
        let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "go").await;
        finish(front, handle).await;

        assert!(lifecycle(&events).is_empty(), "{n}: no agent started: {events:?}");
        assert_eq!(agent_requests(&script).len(), 0, "{n}");
        let last = request_text(&orchestrator_requests(&script).pop().unwrap());
        assert!(last.contains("agents.docs-writer.prompt:") && !last.contains("LEAKED"), "{n}: {last}");
    }
}

/// Records the own-models scope in force at every pick.
struct Spy {
    inner: Arc<Fleet>,
    seen: Mutex<Vec<(Role, Option<String>)>>,
}

impl Models for Spy {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.seen.lock().unwrap().push((role, AgentModels::current().map(|m| m.agent)));
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        self.inner.current(role)
    }
}

#[tokio::test]
async fn an_entry_with_models_or_effort_runs_inside_its_model_scope_and_no_other_agent_does() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    std::fs::write(env.home().join("workflow.toml"), format!("{DOCS_ENTRY}[agents.orchestrator]\nmay_spawn = [\"worker\", \"docs-writer\"]\n")).unwrap();
    std::fs::write(env.root.join("docs-prompt.md"), "WRITE ONLY DOCS\n").unwrap();
    let script = ScriptedProvider::new(vec![
        spawn_call(
            "s1",
            vec![
                json!({"agent": "docs-writer", "goal": "write", "context": [], "write_set": ["docs/a.md"]}),
                writer("worker", "edit", &["src/a.rs"]),
            ],
        ),
        text_reply(&worker_ret(&["docs/a.md"], "written")),
        text_reply(&worker_ret(&["src/a.rs"], "edited")),
        text_reply("done"),
    ]);
    let spy = Arc::new(Spy { inner: Fleet::single(script.clone()), seen: Mutex::new(Vec::new()) });
    let o = open(&env.home(), &env.root, spy.clone(), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let seen = spy.seen.lock().unwrap().clone();
    assert!(seen.contains(&(Role::Worker, Some("docs-writer".to_string()))), "{seen:?}");
    assert!(seen.contains(&(Role::Worker, None)), "the plain worker picks from its role: {seen:?}");
    assert!(seen.iter().filter(|(r, _)| *r == Role::Orchestrator).all(|(_, s)| s.is_none()), "{seen:?}");
}

#[tokio::test]
async fn the_resolved_entry_of_a_built_in_is_stored_with_its_run() {
    let env = Env::new();
    // One at a time, so the scripted replies reach the implementor and the reviewer in spawn order.
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![writer("implementor", "edit", &["src/a.rs"]), agent("reviewer", "check")]),
        text_reply(&worker_ret(&["src/a.rs"], "edited")),
        text_reply(&reviewer_ret(true, &[])),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let stored = rows(&env.db(), "SELECT agent_id, contract FROM subagent_runs ORDER BY agent_id");
    let by_id = |id: &str| -> Value {
        let row = stored.iter().find(|r| r[0] == id).unwrap_or_else(|| panic!("no run {id}: {stored:?}"));
        serde_json::from_str::<Value>(&row[1]).unwrap()["resolved"].clone()
    };
    let implementor = by_id("implementor-1");
    assert_eq!((implementor["name"].as_str(), implementor["base"].as_str(), implementor["max_turns"].as_u64()), (Some("implementor"), Some("implementor"), Some(60)));
    assert_eq!(implementor["access"]["tools"], json!(["read", "search", "edit", "write"]));
    let reviewer = by_id("reviewer-1");
    assert_eq!(reviewer["access"]["tools"], json!(["read", "search", "shell"]));
    assert_eq!(reviewer["effort"], json!("high"));
}
