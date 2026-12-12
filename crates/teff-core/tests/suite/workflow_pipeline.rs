//! The planned turn through the engine: use 1, the `plan` tool, the gate bands, routing, the
//! review loop, outcomes, the runner and git slots, and the understanding.

use crate::loop_common;
use crate::workflow_kit as kit;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::agent::InboxSender;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::protocol::{Event, Role, SessionId, TextKind};
use teff_core::session::Approvals;
use teff_core::subagents::{Manager, SubagentRunner};
use teff_core::testing::{ScriptedProvider, tool_reply};
use teff_core::workflow::{
    GitFlow, Issue, ReviewVerdict, RoutedTask, TaskReport, TaskRunner, Understanding, UnderstandingSlot,
    WorkflowPipeline, WorkflowState,
};
use teff_gate::ask::Use;
use teff_gate::plan::Plan;
use teff_provider::Part;

fn requests_text(script: &ScriptedProvider) -> Vec<String> {
    script.requests().iter().map(|r| format!("{:?}", r.messages)).collect()
}

/// A planned turn with the scripted responses and the default gate answers.
async fn planned(env: &Env, script: Vec<Vec<teff_provider::StreamEvent>>, ask: Ask) -> (Vec<Event>, ScriptedProvider, Arc<Rec>) {
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider.clone(), ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle, models) = (o.front, o.handle, o.models);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    (events, provider, models)
}

fn rows(env: &Env, sql: &'static str) -> Vec<Vec<String>> {
    use rusqlite::types::ValueRef;
    let db = env.db();
    db.read(|c| {
        let mut query = c.prepare(sql)?;
        let n = query.column_count();
        let cells = |r: &rusqlite::Row<'_>| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        ValueRef::Null => "NULL".to_string(),
                        ValueRef::Integer(v) => v.to_string(),
                        ValueRef::Real(v) => v.to_string(),
                        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                        ValueRef::Blob(_) => "blob".to_string(),
                    })
                })
                .collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        Ok(query.query_map([], cells)?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

fn strings(row: &[&str]) -> Vec<String> {
    row.iter().map(|s| s.to_string()).collect()
}

const NOT_RUN: &str = "not run: the gate checks the plan now";

/// How many stored tool results carry the reply for calls the harness did not run.
fn not_run_count(env: &Env) -> usize {
    rows(env, "SELECT content FROM messages WHERE role='tool'")
        .iter()
        .flatten()
        .flat_map(|c| c.lines())
        .filter(|l| *l == NOT_RUN)
        .count()
}

// ---- use 1 ----

async fn ask_once(answer: Option<usize>, prompt_text: &str, script: Vec<Vec<teff_provider::StreamEvent>>) -> (Vec<Event>, ScriptedProvider, usize) {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    ask_in(&env, answer, prompt_text, script).await
}

async fn ask_in(env: &Env, answer: Option<usize>, prompt_text: &str, script: Vec<Vec<teff_provider::StreamEvent>>) -> (Vec<Event>, ScriptedProvider, usize) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => {
            counter.fetch_add(1, Ordering::SeqCst);
            answer.map_or_else(unsure, choice)
        }
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider.clone(), ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, prompt_text).await;
    finish(front, handle).await;
    (events, provider, asked.load(Ordering::SeqCst))
}

#[tokio::test]
async fn questions_and_small_edits_run_direct_and_features_fixes_and_unsure_plan() {
    for (answer, plans) in [(Some(0), false), (Some(1), false), (Some(2), true), (Some(3), true), (None, false)] {
        let script = if plans {
            vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")]
        } else {
            vec![done("the answer")]
        };
        let (events, provider, asked) = ask_once(answer, "what does main do?", script).await;
        assert_eq!(asked, 1, "{answer:?}");
        assert_eq!(events.iter().any(|e| matches!(e, Event::Plan { .. })), plans, "{answer:?}: {events:?}");
        assert_eq!(provider.remaining(), 0, "{answer:?}");
        assert!(errors(&events).is_empty(), "{answer:?}: {events:?}");
    }
}

#[tokio::test]
async fn unknown_use_1_follows_the_rule_score() {
    for (prompt, plans) in [
        ("update a.txt b.txt c.txt d.txt e.txt f.txt g.txt h.txt i.txt j.txt", true),
        ("what does main do?", false),
    ] {
        let env = Env::new();
        configure(&env.home(), false, "", None);
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "i.txt", "j.txt"] {
            std::fs::write(env.root.join(name), "existing\n").unwrap();
        }
        let script = if plans {
            vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")]
        } else {
            vec![done("the answer")]
        };
        let (events, provider, asked) = ask_in(&env, None, prompt, script).await;
        assert_eq!(asked, 1, "{prompt}");
        assert_eq!(events.iter().any(|e| matches!(e, Event::Plan { .. })), plans, "{events:?}");
        assert_eq!(provider.remaining(), 0);
        assert!(errors(&events).is_empty(), "{events:?}");
    }
}

#[tokio::test]
async fn judge_wait_zero_skips_the_question() {
    for (prompt, plans, answer) in [
        ("update a.txt b.txt c.txt d.txt e.txt f.txt g.txt h.txt i.txt j.txt", true, Some(0)),
        ("what does main do?", false, Some(2)),
    ] {
        let env = Env::new();
        std::fs::create_dir_all(env.home()).unwrap();
        std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\njudge_wait_ms=0\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt", "i.txt", "j.txt"] {
            std::fs::write(env.root.join(name), "existing\n").unwrap();
        }
        let script = if plans {
            vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")]
        } else {
            vec![done("the answer")]
        };
        let (events, provider, asked) = ask_in(&env, answer, prompt, script).await;
        assert_eq!(asked, 0, "{prompt}");
        assert_eq!(events.iter().any(|e| matches!(e, Event::Plan { .. })), plans, "{events:?}");
        assert_eq!(provider.remaining(), 0);
        assert!(errors(&events).is_empty(), "{events:?}");
    }
}

#[tokio::test]
async fn a_malformed_entry_for_the_session_agent_fails_closed_and_names_the_key() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    // `read` alone is a valid restriction; the bad `effort` makes the whole entry malformed.
    std::fs::write(env.home().join("workflow.toml"), "[agents.orchestrator]\nread = [\"src/**\"]\neffort = \"max\"\n").unwrap();
    let (events, provider, _) = planned(&env, vec![done("this must never be asked for")], standard(0, 0.9)).await;
    let said = errors(&events);
    assert!(said.iter().any(|m| m.contains("agents.orchestrator") && m.contains("effort")), "the user is told which entry and key: {said:?} {events:?}");
    assert_eq!(provider.remaining(), 1, "the session agent never ran unrestricted");
}

#[tokio::test]
async fn the_direct_prefix_skips_the_question_and_is_not_sent() {
    let (events, provider, asked) = ask_once(Some(2), "!direct add a flag", vec![done("done")]).await;
    assert_eq!(asked, 0);
    assert!(!events.iter().any(|e| matches!(e, Event::Plan { .. })));
    let sent = requests_text(&provider).join("\n");
    assert!(sent.contains("add a flag") && !sent.contains("!direct"), "{sent}");
}

#[tokio::test]
async fn without_a_model_tier_the_rule_decides_whether_to_request_a_plan() {
    tokio::time::timeout(TURN, async {
        for (prompt, plans) in [("what does main do?", false), ("add the serde crate and derive Serialize on Config", true)] {
            let env = Env::new();
            configure(&env.home(), false, "", None);
            std::fs::write(env.home().join("config.toml"), "[judge]\nmode='off'\n[plan]\nenforce=false\n").unwrap();
            let replies = if plans { vec![done("no plan"), done("still no plan"), done("done directly")] } else { vec![done("hello")] };
            let script = ScriptedProvider::new(replies);
            let (mut front, handle) = teff_core::testing::engine_with(&env.root, script.clone(), Approvals::DenyAll, |_| {});
            started(&mut front).await;
            let events = run_turn(&mut front, prompt).await;
            finish(front, handle).await;
            assert_eq!(events.iter().any(|e| matches!(e, Event::Text { text, .. } if text.contains("no plan given;"))), plans, "{events:?}");
            assert_eq!(script.remaining(), 0);
            assert!(errors(&events).is_empty(), "{events:?}");
        }
    }).await.expect("rule planning timed out");
}

// ---- the plan tool ----

#[tokio::test]
async fn the_plan_tool_validates_ids_and_required_fields_and_reports_the_plan() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        tool_reply("", &[("a", "plan", json!({"summary": "s", "tasks": [task("X1", &["a.txt"])]}))]),
        tool_reply("", &[("b", "plan", json!({"summary": "s", "tasks": [{"id": "T1", "title": "t"}]}))]),
        plan_call("d", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let sent = requests_text(&provider).join("
");
    assert!(sent.contains("must look like T1"), "bad id: {sent}");
    assert!(sent.contains("verification") || sent.contains("write_set"), "required fields: {sent}");
    let plans: Vec<_> = events.iter().filter(|e| matches!(e, Event::Plan { .. })).collect();
    assert_eq!(plans.len(), 1, "only the valid call is a plan: {events:?}");
    assert!(matches!(plans[0], Event::Plan { tasks: 1, understanding, .. } if understanding == "change a"));
}

#[tokio::test]
async fn the_plan_tool_validates_the_understanding_length_and_reports_the_plan() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let long = "x".repeat(201);
    let script = vec![
        tool_reply("", &[("c", "plan", json!({"summary": long, "tasks": [task("T1", &["a.txt"])]}))]),
        plan_call("d", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let sent = requests_text(&provider).join("
");
    assert!(sent.contains("at most 200 characters"), "understanding length: {sent}");
    let plans: Vec<_> = events.iter().filter(|e| matches!(e, Event::Plan { .. })).collect();
    assert_eq!(plans.len(), 1, "only the valid call is a plan: {events:?}");
    assert!(matches!(plans[0], Event::Plan { tasks: 1, understanding, .. } if understanding == "change a"));
}

#[tokio::test]
async fn tasks_are_offered_to_the_session_agent_and_not_to_depth_one() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
    let (_, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let reqs = provider.requests();
    let schema = |i: usize| reqs[i].tools.iter().find(|t| t.name == "plan").map(|t| t.schema.clone());
    assert!(schema(0).unwrap()["properties"].get("tasks").is_some(), "depth 0 takes tasks");
    assert!(schema(reqs.len() - 1).is_none(), "the writing depth-one agent is offered no plan");
}

#[tokio::test]
async fn writes_are_refused_until_the_gate_passes_the_plan() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        tool_reply("", &[("w", "write", json!({"path": "early.txt", "content": "early"}))]),
        tool_reply("", &[("w2", "write", json!({"path": "a.txt", "content": "later"}))]),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let first = format!("{:?}", provider.requests()[0]);
    assert!(first.contains("plan required: call the plan tool, then stop; edits are refused until the gate passes"), "{first}");
    assert_eq!(not_run_count(&env), 1, "the early write is not run");
    assert!(!env.root.join("early.txt").exists());
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "later", "the task run may write");
    assert!(errors(&events).is_empty(), "{events:?}");
    let task_request = format!("{:?}", provider.requests().last().unwrap());
    assert!(!task_request.contains("plan required"), "cleared once the gate passed: {task_request}");
}

#[tokio::test]
async fn no_plan_after_two_runs_defaults_to_direct_with_a_notice_and_may_write() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        done("let me think"),
        done("still thinking"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "direct"}))]),
        done("written"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "direct");
    let notices = events
        .iter()
        .filter(|e| matches!(
            e,
            Event::Text { kind: TextKind::Finding, text, done: true }
                if text == "no plan given; running this turn directly"
        ))
        .count();
    assert_eq!(notices, 1, "{events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Plan { .. })), "{events:?}");
    let texts = requests_text(&provider);
    let nudge = &texts[1];
    assert!(nudge.contains("call the plan tool now with"), "{nudge}");
    assert!(nudge.contains(r#"\"summary\""#) && nudge.contains(r#"\"tasks\""#), "{nudge}");
    let fallback = &texts[2];
    assert!(fallback.contains("planning is skipped for this turn; continue with the request directly, without the plan tool"), "{fallback}");
    assert_eq!(fallback.matches("add the feature").count(), 1, "the prompt is not re-sent: {fallback}");
    let last = format!("{:?}", provider.requests()[2].messages.last().unwrap());
    assert!(!last.contains("plan required"), "{last}");
    assert!(matches!(events.last(), Some(Event::TurnEnded { .. })));
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn no_plan_after_two_runs_is_an_error_and_ends_the_turn() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"on_missing_plan": "fail"}})));
    let (events, provider, _) = planned(&env, vec![done("let me think"), done("still thinking")], standard(2, 0.9)).await;
    let e = errors(&events);
    assert_eq!(e.len(), 1, "{events:?}");
    assert!(e[0].contains("no plan"), "{e:?}");
    assert!(requests_text(&provider)[1].contains("call the plan tool now"));
    assert!(matches!(events.last(), Some(Event::TurnEnded { .. })));
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_plan_without_tasks_gets_one_nudge_and_then_passes() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        tool_reply("", &[("a", "plan", json!({"summary": "change a"}))]),
        done("planned"),
        plan_call("b", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(requests_text(&provider)[2].contains("call the plan tool now"));
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
}

#[tokio::test]
async fn calls_after_a_recorded_plan_do_not_stop_the_replan_round() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![bad_task()]),
        tool_reply("", &[
            ("r1", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
            ("r2", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
            ("r3", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
        ]),
        plan_call("revised", "change a", vec![task("T1", &["a.txt"])]),
        done("replanned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "replanned"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("re-plan rounds must terminate");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "replanned");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert_eq!(not_run_count(&env), 3, "the three plan calls after the recorded plan are not run");
    assert!(!events.iter().any(|e| matches!(e, Event::Status { target, .. } if target == "plan failed 3 times in a row")));
    assert!(events.iter().any(|e| matches!(e, Event::Gate { verdict: teff_core::protocol::GateVerdict::No, .. })));
    assert!(requests_text(&provider)[2].contains("re-plan; treat as constraints:"));
    assert!(provider.requests()[3].messages.iter().flat_map(|m| &m.parts).any(|p| matches!(
        p, Part::ToolResult { id, is_error: false, .. } if id == "revised"
    )), "the revision must be recorded");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_replan_round_reaches_the_model_after_the_refusal_limit() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let taskless = |id: &str| (id.to_string(), "plan", json!({"summary": "change a"}));
    let calls: Vec<(String, &str, Value)> = ["r1", "r2", "r3", "r4"].into_iter().map(taskless).collect();
    let refs: Vec<(&str, &str, Value)> = calls.iter().map(|(i, n, v)| (i.as_str(), *n, v.clone())).collect();
    let script = vec![
        plan_call("p", "change a", vec![bad_task()]),
        done("planned"),
        tool_reply("", &refs),
        plan_call("revised", "change a", vec![task("T1", &["a.txt"])]),
        done("replanned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "replanned"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("re-plan rounds must terminate");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Status { target, .. }
        if target == "plan failed 3 times in a row")).count(), 1, "{events:?}");
    assert!(requests_text(&provider)[3].contains("call the plan tool now with"));
    let revised = tool_result(&provider, "revised");
    assert!(!revised.1 && revised.0.starts_with("plan recorded (1 tasks)"), "the nudge must grant a revision: {revised:?}");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "replanned");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn the_direct_fallback_reaches_the_model_after_the_refusal_limit() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"on_missing_plan": "direct"}})));
    let script = vec![
        tool_reply("", &[("p", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[
            ("r1", "plan", json!({"summary": "change a"})),
            ("r2", "plan", json!({"summary": "change a"})),
            ("r3", "plan", json!({"summary": "change a"})),
        ]),
        tool_reply("", &[("nudged", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[
            ("r4", "plan", json!({"summary": "change a"})),
            ("r5", "plan", json!({"summary": "change a"})),
            ("r6", "plan", json!({"summary": "change a"})),
        ]),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "direct"}))]),
        done("written"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("the direct fallback must terminate");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "direct");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Status { target, .. }
        if target == "plan failed 3 times in a row")).count(), 2, "{events:?}");
    assert!(requests_text(&provider)[2].contains("call the plan tool now with"));
    assert!(provider.requests()[3].messages.iter().flat_map(|m| &m.parts).any(|p| matches!(
        p, Part::ToolResult { id, is_error: false, .. } if id == "nudged"
    )), "the nudge must grant a revision");
    assert!(requests_text(&provider)[4].contains("planning is skipped for this turn; continue with the request directly, without the plan tool"));
    assert!(routed(&events).is_empty(), "{events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn plan_replies_in_a_gate_round_say_stop() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        tool_reply("", &[("no_tasks", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[
            ("r1", "plan", json!({"summary": "change a"})),
            ("r2", "plan", json!({"summary": "change a"})),
        ]),
        done("needs tasks"),
        plan_call("tasks", "change a", vec![task("T1", &["a.txt"])]),
        tool_reply("", &[
            ("r3", "plan", json!({"summary": "change a", "tasks": [task("T1", &["a.txt"])]})),
            ("r4", "plan", json!({"summary": "change a", "tasks": [task("T1", &["a.txt"])]})),
        ]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("gate reply checks must terminate");
    let requests = provider.requests();
    let result = |id: &str| requests.iter().flat_map(|r| &r.messages).flat_map(|m| &m.parts).find_map(|p| match p {
        Part::ToolResult { id: got, content, is_error } if got == id => Some((content.as_str(), *is_error)),
        _ => None,
    }).unwrap_or_else(|| panic!("missing result {id}"));
    assert_eq!(result("no_tasks"), (
        "plan recorded (one line); the gate needs tasks: call plan again with tasks (id, title, steps, write_set, verification), then end your reply", false
    ));
    assert_eq!(result("tasks"), (
        "plan recorded (1 tasks); stop now and end your reply: the gate checks the plan when you stop, and nothing may change before then", false
    ));
    for (id, calls) in [("r1", 2), ("r2", 3)] {
        let expected = format!("plan already recorded ({calls} calls this turn); stop now and end your reply: the gate checks the plan when you stop");
        assert_eq!(result(id), (expected.as_str(), true));
    }
    assert_eq!(not_run_count(&env), 2, "r3 and r4 follow the recorded task plan and are not run");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn plan_replies_outside_a_gate_round_are_unchanged() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned directly"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(1, 0.9)),
    ).await.expect("a direct turn must terminate");
    let requests = provider.requests();
    let result = requests.iter().flat_map(|r| &r.messages).flat_map(|m| &m.parts).find_map(|p| match p {
        Part::ToolResult { id, content, is_error } if id == "p" => Some((content.as_str(), *is_error)),
        _ => None,
    }).expect("the provider saw the direct plan reply");
    assert_eq!(result, (
        "plan recorded (1 tasks); proceed with the change now, do not call plan again unless the work changes", false
    ));
    assert!(routed(&events).is_empty(), "{events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

// ---- plan rounds under plan.enforce ----

/// `planned` for a prompt other than the default one.
async fn planned_for(env: &Env, prompt: &str, script: Vec<Vec<teff_provider::StreamEvent>>, ask: Ask) -> (Vec<Event>, ScriptedProvider) {
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider.clone(), ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, prompt).await;
    finish(front, handle).await;
    (events, provider)
}

/// The content and error flag of the tool result `id`, as the provider saw it.
fn tool_result(provider: &ScriptedProvider, id: &str) -> (String, bool) {
    provider.requests().iter().flat_map(|r| &r.messages).flat_map(|m| &m.parts).find_map(|p| match p {
        Part::ToolResult { id: got, content, is_error } if got == id => Some((content.clone(), *is_error)),
        _ => None,
    }).unwrap_or_else(|| panic!("missing result {id}"))
}

#[tokio::test]
async fn enforced_replan_round_reaches_the_write() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    let script = vec![
        plan_call("p", "change a", vec![bad_task()]),
        tool_reply("", &[
            ("r1", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
            ("r2", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
            ("r3", "plan", json!({"summary": "change a", "tasks": [bad_task()]})),
        ]),
        plan_call("revised", "change a", vec![task("T1", &["a.txt"])]),
        done("replanned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "replanned"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("enforced re-plan rounds must terminate");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "replanned");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert!(!tool_result(&provider, "revised").1, "the revision must be recorded");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn enforced_direct_fallback_reaches_the_write() {
    let env = Env::new();
    configure(&env.home(), true, "", Some(json!({"gate": {"on_missing_plan": "direct"}})));
    let prompt = "update a.txt b.txt c.txt d.txt e.txt f.txt g.txt h.txt i.txt j.txt";
    let script = vec![
        tool_reply("", &[("p", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[
            ("r1", "plan", json!({"summary": "change a"})),
            ("r2", "plan", json!({"summary": "change a"})),
            ("r3", "plan", json!({"summary": "change a"})),
        ]),
        tool_reply("", &[("nudged", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[
            ("r4", "plan", json!({"summary": "change a"})),
            ("r5", "plan", json!({"summary": "change a"})),
            ("r6", "plan", json!({"summary": "change a"})),
        ]),
        tool_reply("", &[("early", "write", json!({"path": "a.txt", "content": "early"}))]),
        tool_reply("", &[("steps", "plan", json!({"summary": "change a", "steps": ["edit a.txt", "check a.txt"]}))]),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "direct"}))]),
        done("written"),
    ];
    let (events, provider) = tokio::time::timeout(
        TURN, planned_for(&env, prompt, script, standard(2, 0.9)),
    ).await.expect("the enforced direct fallback must terminate");
    let early = tool_result(&provider, "early");
    assert!(early.1 && early.0.contains("plan too short"), "{early:?}");
    assert!(!tool_result(&provider, "steps").1, "the fallback must grant a revision");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "direct");
    assert!(routed(&events).is_empty(), "{events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn enforced_write_in_a_gate_round_gets_the_pending_reply() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    let script = vec![
        tool_reply("", &[("early", "write", json!({"path": "early.txt", "content": "early"}))]),
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a pending write must terminate");
    assert_eq!(tool_result(&provider, "early"), (format!("gate: {}", teff_core::workflow::PLAN_PENDING), true));
    assert!(!env.root.join("early.txt").exists());
    assert!(!env.root.join("a.txt").exists());
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn tasks_after_a_taskless_plan_are_recorded_in_a_gate_round() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    let script = vec![
        tool_reply("", &[("first", "plan", json!({"summary": "change a"}))]),
        tool_reply("", &[("second", "plan", json!({"summary": "change a", "tasks": [task("T1", &["a.txt"])]}))]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "tasked"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a tasks retry must terminate");
    let second = tool_result(&provider, "second");
    assert!(!second.1 && second.0.starts_with("plan recorded (1 tasks)"), "{second:?}");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "tasked");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_taskless_replan_gets_one_nudge() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    let script = vec![
        plan_call("a", "change a", vec![bad_task()]),
        done("planned"),
        tool_reply("", &[("taskless", "plan", json!({"summary": "change a"}))]),
        done("stopping"),
        plan_call("b", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "nudged"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a taskless re-plan must terminate");
    let sent = requests_text(&provider);
    assert!(sent[2].contains("re-plan; treat as constraints:"), "{}", sent[2]);
    assert!(!sent[3].contains("call the plan tool now"), "{}", sent[3]);
    assert!(sent[4].contains("call the plan tool now"), "{}", sent[4]);
    assert!(!tool_result(&provider, "b").1, "the nudge must grant a revision");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "nudged");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

// ---- the gate bands ----

fn eleven_requirements() -> Value {
    let mut t = task("T1", &["a.txt"]);
    t["requirements"] = json!((0..10).map(|i| format!("requirement {i}")).collect::<Vec<_>>());
    t
}

#[tokio::test]
async fn fill_gaps_investigates_the_missing_items_then_regates() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let scope_asks = Arc::new(AtomicUsize::new(0));
    let counter = scope_asks.clone();
    // Scope and coverage share one request (ADR 0025); the scope question is the first one asked.
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Coverage if counter.fetch_add(1, Ordering::SeqCst) == 0 => unsure(),
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![
        plan_call("a", "change a", vec![eleven_requirements()]),
        done("planned"),
        plan_call("b", "change a", vec![eleven_requirements()]),
        done("investigated"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, ask).await;
    let gates: Vec<f32> = events.iter().filter_map(|e| if let Event::Gate { weight, .. } = e { Some(*weight) } else { None }).collect();
    assert_eq!(gates.len(), 3, "plan, plan again, review: {events:?}");
    assert!(gates[0] >= 0.75 && gates[0] < 0.85, "{gates:?}");
    assert!(gates[1] >= 0.85, "{gates:?}");
    let sent = requests_text(&provider);
    assert!(sent[2].contains("investigate exactly these items, then call the plan tool again"), "{}", sent[2]);
    assert!(sent[2].contains("scope"), "the missing item is named");
    let plans = events.iter().filter(|e| matches!(e, Event::Plan { .. })).count();
    assert_eq!(plans, 2, "the identical second plan is accepted as a revision: {events:?}");
    assert_eq!(routed(&events).len(), 1);
}

fn bad_task() -> Value {
    let mut t = task("T1", &["a.txt"]);
    t["files"] = json!(["src/missing.rs"]);
    t
}

#[tokio::test]
async fn replan_carries_the_failed_checks_as_constraints() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("a", "change a", vec![bad_task()]),
        done("planned"),
        plan_call("b", "change a", vec![task("T1", &["a.txt"])]),
        done("replanned"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let sent = requests_text(&provider);
    assert!(sent[2].contains("re-plan; treat as constraints:") && sent[2].contains("src/missing.rs"), "{}", sent[2]);
    assert_eq!(routed(&events).len(), 1, "the second plan passed: {events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::Gate { verdict: teff_core::protocol::GateVerdict::No, .. })));
}

#[tokio::test]
async fn escalate_shows_the_evidence_and_ends_the_turn_within_the_caps() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"max_replans": 1}})));
    let script = vec![
        plan_call("a", "change a", vec![bad_task()]),
        done("planned"),
        plan_call("b", "change a", vec![bad_task()]),
        done("replanned"),
    ];
    let (events, provider, models) = planned(&env, script, standard(2, 0.9)).await;
    let question = events
        .iter()
        .find_map(|e| match e {
            Event::Text { kind: TextKind::Question, text, .. } => Some(text.clone()),
            _ => None,
        })
        .expect("a question block");
    assert!(question.contains("1 re-plans") && question.contains("src/missing.rs"), "{question}");
    assert!(routed(&events).is_empty());
    assert_eq!(provider.remaining(), 0, "no further run after the cap");
    assert_eq!(models.roles().len(), 4, "two plan runs, no task run");
    assert!(matches!(events.last(), Some(Event::TurnEnded { .. })));
}

#[tokio::test]
async fn an_unrequested_third_plan_call_in_one_run_is_still_refused() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("a", "first", vec![task("T1", &["a.txt"])]),
        plan_call("b", "second", vec![task("T1", &["a.txt"])]),
        plan_call("c", "third", vec![task("T1", &["a.txt"])]),
        done("planned"),
    ];
    // A direct turn: in a gate round the run ends after the recorded plan (see the pipeline tests).
    let (events, provider, _) = planned(&env, script, standard(1, 0.9)).await;
    assert!(requests_text(&provider).join("\n").contains("plan already recorded"));
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Plan { .. })).count(), 2);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Gate { .. })).count(), 0, "no gate on a direct turn");
    assert_eq!(provider.remaining(), 0);
}

// ---- routing and the review loop ----

fn labelled(events: &[Event]) -> Vec<(String, String)> {
    routed(events)
}

#[tokio::test]
async fn an_easy_task_runs_as_worker_and_an_auth_task_as_implementor() {
    let env = Env::new();
    configure(&env.home(), false, "[routing.difficulty]\nrisk_path = 1.0\n", None);
    let script = vec![
        plan_call("p", "two changes", vec![task("T1", &["docs/readme.md"]), task("T2", &["src/auth/login.rs"])]),
        done("planned"),
        done("first done"),
        done("second done"),
    ];
    let (events, _, models) = planned(&env, script, standard(2, 0.9)).await;
    assert_eq!(labelled(&events), [("T1".into(), "worker".into()), ("T2".into(), "implementor".into())]);
    assert_eq!(models.roles(), [Role::Orchestrator, Role::Orchestrator, Role::Worker, Role::Implementor]);
    let routed_line = events.iter().find_map(|e| match e {
        Event::Status { verb, reason: Some(r), .. } if verb == "routed" => Some(r.clone()),
        _ => None,
    });
    assert!(routed_line.unwrap().starts_with("difficulty 0.0"));
    let stored = rows(&env, "SELECT task_id, role, attempt, outcome FROM routing_outcomes ORDER BY task_id");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0][1], "worker");
    assert_eq!(stored[1][1], "implementor");
    assert!(stored.iter().all(|r| r[3] == "success"), "{stored:?}");
}

#[tokio::test]
async fn judge_difficulty_can_raise_a_task_and_unsure_uses_the_static_signal() {
    for (judge, want_role, want_judge) in [(Some(4), "implementor", Some(1.0)), (Some(1), "worker", Some(0.25)), (None, "worker", None)] {
        let env = Env::new();
        configure(&env.home(), false, "", None);
        let ask: Ask = Arc::new(move |use_, _, _| match use_ {
            Use::NeedsPlan => choice(2),
            Use::Difficulty => judge.map_or_else(unsure, score),
            Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
            _ => unsure(),
        });
        let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
        let (events, _, _) = planned(&env, script, ask).await;
        assert_eq!(labelled(&events), [("T1".into(), want_role.into())], "{judge:?}");
        let stored = rows(&env, "SELECT difficulty, static_difficulty, laya_difficulty FROM routing_outcomes");
        let difficulty: f32 = stored[0][0].parse().unwrap();
        assert!((difficulty - want_judge.unwrap_or(0.035)).abs() < 1e-3, "{stored:?}");
        assert_eq!(stored[0][2] == "NULL", want_judge.is_none(), "{stored:?}");
    }
}

fn flaky_review(passes_from: usize) -> Ask {
    let asked = Arc::new(AtomicUsize::new(0));
    Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Requirement if asked.fetch_add(1, Ordering::SeqCst) < passes_from => noul(0.1, false),
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    })
}

#[tokio::test]
async fn a_failed_review_reruns_once_as_implementor_with_the_issues() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("first try"), done("second try")];
    let (events, provider, models) = planned(&env, script, flaky_review(1)).await;
    assert_eq!(models.roles(), [Role::Orchestrator, Role::Orchestrator, Role::Worker, Role::Implementor]);
    let sent = requests_text(&provider);
    assert!(!sent[2].contains("Fix these review issues"));
    assert!(sent[3].contains("Fix these review issues") && sent[3].contains("Is requirement 1 met: it works?"), "{}", sent[3]);
    assert!(errors(&events).is_empty() && !texts(&events).iter().any(|t| t.contains("failed review")), "{events:?}");
    let stored = rows(&env, "SELECT role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(stored, [strings(&["worker", "1", "failure"]), strings(&["implementor", "2", "success"])]);
    let decided = rows(&env, "SELECT count(*) FROM gate_decisions WHERE outcome='success'");
    assert_ne!(decided[0][0], "0", "set_outcome reached the gate decisions");
}

#[tokio::test]
async fn a_second_failure_stops_the_plan_with_the_issues() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "two changes", vec![task("T1", &["a.txt"]), task("T2", &["b.txt"])]),
        done("planned"),
        done("first try"),
        done("second try"),
    ];
    let (events, provider, _) = planned(&env, script, flaky_review(usize::MAX)).await;
    let error = events
        .iter()
        .find_map(|e| match e {
            Event::Text { kind: TextKind::Error, text, .. } => Some(text.clone()),
            _ => None,
        })
        .expect("the issues are shown");
    assert!(error.contains("T1") && error.contains("Is requirement 1 met"), "{error}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(routed(&events).iter().filter(|(t, _)| t == "T2").count(), 0, "T2 never started");
    let stored = rows(&env, "SELECT task_id, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(stored.iter().all(|r| r[0] == "T1" && r[2] == "failure"));
    let failed = rows(&env, "SELECT count(*) FROM gate_decisions WHERE outcome='failure'");
    assert_ne!(failed[0][0], "0");
}

// ---- the default runner ----

#[tokio::test]
async fn the_default_runner_briefs_the_task_confines_its_writes_and_reviews() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "other.txt", "content": "no"}))]),
        tool_reply("", &[("w2", "write", json!({"path": "a.txt", "content": "yes"}))]),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let reqs = requests_text(&provider);
    let brief = &reqs[2];
    for needle in ["Task T1: task T1", "Steps", "make the change", "You may change only", "- a.txt", "Verify with", "echo verify", "Requirements", "it works"] {
        assert!(brief.contains(needle), "{needle}: {brief}");
    }
    assert!(reqs[3].contains("outside write_set"), "{}", reqs[3]);
    assert!(!env.root.join("other.txt").exists());
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "yes");
    let reviews = events.iter().filter(|e| matches!(e, Event::Status { verb, target, .. } if verb == "checking" && target == "echo verify")).count();
    assert!(reviews >= 1, "the review gate ran the verification command: {events:?}");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Gate { .. })).count(), 2, "plan and review");
}

#[tokio::test]
async fn a_default_runner_task_agent_is_not_bound_to_the_first_task_contract_of_the_main_agent() {
    let env = Env::new();
    configure(&env.home(), true, "", None);
    std::fs::write(env.home().join("workflow.toml"), "version = 2\n[agents.orchestrator.deviation]\nmain_contract = true\n").unwrap();
    let script = vec![
        plan_call("p", "two changes", vec![task("T1", &["a.txt"]), task("T2", &["b.txt"])]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "one"}))]),
        done("first done"),
        tool_reply("", &[("w2", "write", json!({"path": "b.txt", "content": "two"}))]),
        done("second done"),
    ];
    // The review of the shared checkout may fail T2 afterwards; the write itself is what this checks.
    let (_, provider, _) = tokio::time::timeout(TURN, planned(&env, script, standard(2, 0.9)))
        .await
        .expect("the planned turn must terminate");
    assert!(!tool_result(&provider, "w2").1, "{:?}", tool_result(&provider, "w2"));
    assert_eq!(std::fs::read_to_string(env.root.join("b.txt")).unwrap(), "two", "T2 writes under its own write set");
}

#[tokio::test]
async fn a_default_runner_task_agent_gets_the_role_entry_access() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    std::fs::write(env.home().join("workflow.toml"), "version = 2\n[agents.worker]\nwrite = [\"docs/**\"]\n").unwrap();
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "no"}))]),
        done("task done"),
    ];
    let (_, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    let (text, is_error) = tool_result(&provider, "w1");
    assert!(is_error || text.starts_with("denied"), "{text}");
    assert!(text.contains("outside agent write globs:"), "{text}");
    assert!(!env.root.join("a.txt").exists(), "the entry's write globs hold for a runner agent");
}

/// A check that logs each run and passes only once `marker.txt` exists.
fn marker_check() -> &'static str {
    if cfg!(windows) {
        "Add-Content runs.log ran; if (Test-Path marker.txt) { exit 0 } else { exit 1 }"
    } else {
        "echo ran >> runs.log; test -f marker.txt"
    }
}

#[tokio::test]
async fn a_check_shared_with_a_later_task_runs_at_the_last_one() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let (mut t1, mut t2) = (task("T1", &["a.txt"]), task("T2", &["marker.txt"]));
    t1["verification"] = json!([format!("  {}  ", marker_check())]);
    t2["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a and b", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        reviewer_ret(true),
        tool_reply("", &[("w2", "write", json!({"path": "marker.txt", "content": "m"}))]),
        worker_ret("marker.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    assert!(errors(&events).is_empty() && !texts(&events).iter().any(|t| t.contains("failed review")), "{events:?}");
    assert_eq!(provider.remaining(), 0, "no fix attempt");
    assert_eq!(std::fs::read_to_string(env.root.join("runs.log")).unwrap().lines().count(), 1);
    let stored = rows(&env, "SELECT task_id, outcome FROM routing_outcomes ORDER BY task_id");
    assert_eq!(stored, [strings(&["T1", "success"]), strings(&["T2", "success"])]);
}

#[tokio::test]
async fn a_check_on_one_task_still_runs_there() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let (mut t1, t2) = (task("T1", &["marker.txt"]), task("T2", &["a.txt"]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change two files", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "marker.txt", "content": "m"}))]),
        worker_ret("marker.txt"),
        reviewer_ret(true),
        tool_reply("", &[("w2", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(std::fs::read_to_string(env.root.join("runs.log")).unwrap().lines().count(), 1);
}

#[tokio::test]
async fn an_early_check_that_needs_a_later_task_is_deferred() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let (mut t1, t2) = (task("T1", &["a.txt"]), task("T2", &["marker.txt"]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a, then mark", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        reviewer_ret(true),
        tool_reply("", &[("w2", "write", json!({"path": "marker.txt", "content": "m"}))]),
        worker_ret("marker.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let all = texts(&events);
    assert!(errors(&events).is_empty() && !all.iter().any(|t| t.contains("failed review") || t.contains("still fails")), "{events:?}");
    let warning = format!("task T1: its check failed; it runs again after the last task: {}", marker_check());
    assert_eq!(all.iter().filter(|t| **t == warning).count(), 1, "one warning: {all:?}");
    assert_eq!(provider.remaining(), 0, "no fix attempt");
    assert_eq!(std::fs::read_to_string(env.root.join("runs.log")).unwrap().lines().count(), 2, "at T1's review and after the last task");
    let stored = rows(&env, "SELECT task_id, outcome FROM routing_outcomes ORDER BY task_id");
    assert_eq!(stored, [strings(&["T1", "success"]), strings(&["T2", "success"])]);
}

#[tokio::test]
async fn a_deferred_check_that_still_fails_fails_the_run() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let (mut t1, t2) = (task("T1", &["a.txt"]), task("T2", &["b.txt"]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a and b", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        reviewer_ret(true),
        tool_reply("", &[("w2", "write", json!({"path": "b.txt", "content": "b"}))]),
        worker_ret("b.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let wanted = format!("task T1's check still fails after the last task: {}", marker_check());
    let errs: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind: TextKind::Error, text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(errs.iter().any(|t| t.starts_with(&wanted)), "{errs:?}");
    assert!(!texts(&events).iter().any(|t| t.contains("failed review")), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(std::fs::read_to_string(env.root.join("runs.log")).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn a_rejected_task_is_not_deferred() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let (mut t1, t2) = (task("T1", &["a.txt"]), task("T2", &["marker.txt"]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a, then mark", vec![t1, t2]),
        done("planned"),
        worker_ret("a.txt"),
        reviewer_ret(false),
        worker_ret("a.txt"),
        reviewer_ret(false),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let all = texts(&events);
    assert!(all.iter().any(|t| t.contains("task T1 failed review twice")), "{all:?}");
    assert!(!all.iter().any(|t| t.contains("it runs again after the last task")), "{all:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(started_roles(&events), [Role::Worker, Role::Reviewer, Role::Implementor, Role::Reviewer]);
    let stored = rows(&env, "SELECT task_id, role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(stored, [strings(&["T1", "worker", "1", "failure"]), strings(&["T1", "implementor", "2", "failure"])]);
}

#[tokio::test]
async fn the_last_task_does_not_defer() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let mut t1 = task("T1", &["a.txt"]);
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a", vec![t1]),
        done("planned"),
        worker_ret("a.txt"),
        reviewer_ret(true),
        worker_ret("a.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let all = texts(&events);
    assert!(all.iter().any(|t| t.contains("task T1 failed review twice")), "{all:?}");
    assert!(!all.iter().any(|t| t.contains("it runs again after the last task") || t.contains("still fails after the last task")), "{all:?}");
    assert_eq!(provider.remaining(), 0, "a fix attempt followed");
    assert_eq!(std::fs::read_to_string(env.root.join("runs.log")).unwrap().lines().count(), 2, "one run per review, none after");
}

#[tokio::test]
async fn a_git_verification_is_dropped_without_a_repository() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let mut t1 = task("T1", &["a.txt"]);
    t1["verification"] = json!(["git status", "echo verify"]);
    let script = vec![
        plan_call("p", "change a", vec![t1]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        done("T1 done"),
    ];
    let (events, _, _) = planned(&env, script, standard(2, 0.9)).await;
    let checked: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "checking" => Some(target.as_str()),
            _ => None,
        })
        .collect();
    assert!(!checked.contains(&"git status"), "the git check never ran: {checked:?}");
    assert!(checked.contains(&"echo verify"), "{checked:?}");
    let all = texts(&events);
    assert_eq!(all.iter().filter(|t| t.contains("dropped verification `git status`")).count(), 1, "one warning line: {all:?}");
}

#[tokio::test]
async fn a_command_that_repeats_a_verification_is_dropped() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let repeat = if cfg!(windows) { "Add-Content runs.log ran" } else { "echo ran >> runs.log" };
    let commands_only = json!({
        "id": "T1", "title": "task T1", "steps": [], "write_set": [],
        "commands": ["echo made > made.txt", format!("  {repeat}  ")], "verification": [repeat],
        "requirements": ["it works"], "files": [], "est_lines": 20
    });
    let script = vec![plan_call("p", "make the file", vec![commands_only]), done("planned")];
    let wait = planned(&env, script, standard(2, 0.9));
    let (events, _, _) = tokio::time::timeout(TURN, wait).await.expect("the turn ended");
    assert!(env.root.join("made.txt").exists(), "the other command ran");
    let runs = std::fs::read_to_string(env.root.join("runs.log")).unwrap();
    assert_eq!(runs.lines().count(), 1, "only the verification ran it: {runs:?} {events:?}");
}

#[tokio::test]
async fn a_git_command_is_dropped_without_a_repository() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let commands_only = json!({
        "id": "T1", "title": "task T1", "steps": [], "write_set": [],
        "commands": ["echo made > made.txt", "git status > git.txt"], "verification": ["echo verify"],
        "requirements": ["it works"], "files": [], "est_lines": 20
    });
    let script = vec![plan_call("p", "make the file", vec![commands_only]), done("planned")];
    let (events, _, _) = planned(&env, script, standard(2, 0.9)).await;
    assert!(env.root.join("made.txt").exists(), "the other command ran");
    assert!(!env.root.join("git.txt").exists(), "the git command never ran");
    let all = texts(&events);
    assert_eq!(all.iter().filter(|t| t.contains("dropped command `git status > git.txt`")).count(), 1, "one warning line: {all:?}");
}

#[tokio::test]
async fn the_default_runner_makes_no_model_call_for_a_commands_only_task() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let commands_only = json!({
        "id": "T1", "title": "task T1", "steps": [], "write_set": [],
        "commands": ["echo made > made.txt"], "verification": ["echo verify"],
        "requirements": ["it works"], "files": [], "est_lines": 20
    });
    let script = vec![plan_call("p", "make the file", vec![commands_only]), done("planned")];
    let (_, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    assert!(env.root.join("made.txt").exists(), "the harness ran the command");
    assert!(requests_text(&provider).iter().all(|r| !r.contains("Task T1:")), "no brief was sent");
    assert_eq!(provider.remaining(), 0);
}

// ---- the review gate advises under the subagent runner ----

fn worker_ret(file: &str) -> Vec<teff_provider::StreamEvent> {
    done(&json!({"files_changed": [file], "check_output": "ok", "summary": "changed"}).to_string())
}

fn reviewer_ret(approved: bool) -> Vec<teff_provider::StreamEvent> {
    let issues = if approved { json!([]) } else { json!([{"severity": "major", "location": "a.txt:3", "text": "off by one"}]) };
    done(&json!({"approved": approved, "issues": issues}).to_string())
}

/// The review gate's requirement answer; everything else as `standard`.
fn review_answer(p: f32, yes: bool) -> Ask {
    Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Requirement => noul(p, yes),
        Use::Coverage | Use::Scope => noul(0.9, true),
        Use::ReturnValid => noul(0.9, true),
        _ => unsure(),
    })
}

/// A planned turn whose tasks run through the subagent runner, with a bounded wait.
async fn subagent_turn(env: &Env, script: Vec<Vec<teff_provider::StreamEvent>>, ask: Ask) -> (Vec<Event>, ScriptedProvider) {
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider.clone(), ask, vec![], Approvals::DenyAll, |b| {
        let manager = b.get::<Manager>().expect("installed");
        b.get::<WorkflowState>().expect("installed").set_runner(Arc::new(SubagentRunner::new(manager)));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = tokio::time::timeout(TURN, run_turn(&mut front, "add the feature")).await.expect("the turn ended");
    finish(front, handle).await;
    (events, provider)
}

fn doubts(events: &[Event]) -> Vec<(TextKind, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind, text, .. } if text.starts_with("the gate has doubts about task") => Some((*kind, text.clone())),
            _ => None,
        })
        .collect()
}

fn started_roles(events: &[Event]) -> Vec<Role> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentStarted { role, .. } => Some(*role),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_low_scoring_yes_passes_the_task_with_a_warning() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), worker_ret("a.txt"), reviewer_ret(true)];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.1, false)).await;
    assert!(errors(&events).is_empty() && !texts(&events).iter().any(|t| t.contains("failed review")), "{events:?}");
    assert_eq!(provider.remaining(), 0, "no fix attempt");
    assert_eq!(started_roles(&events), [Role::Worker, Role::Reviewer]);
    let warned = doubts(&events);
    assert_eq!(warned.len(), 1, "{events:?}");
    assert_eq!(warned[0].0, TextKind::Finding);
    assert!(warned[0].1.starts_with("the gate has doubts about task T1; continuing"), "{}", warned[0].1);
    assert!(warned[0].1.contains("Is requirement 1 met: it works?"), "{}", warned[0].1);
    let stored = rows(&env, "SELECT task_id, role, outcome FROM routing_outcomes");
    assert_eq!(stored, [strings(&["T1", "worker", "success"])]);
}

#[tokio::test]
async fn a_yes_at_fill_has_no_task_warning() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), worker_ret("a.txt"), reviewer_ret(true)];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert!(doubts(&events).is_empty(), "{events:?}");
}

#[tokio::test]
async fn a_no_verdict_still_fails_the_task() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let mut failing = task("T1", &["a.txt"]);
    failing["verification"] = json!(["exit 1"]);
    let script = vec![plan_call("p", "change a", vec![failing]), done("planned"), worker_ret("a.txt"), reviewer_ret(true), worker_ret("a.txt"), reviewer_ret(true)];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    assert!(texts(&events).iter().any(|t| t.contains("task T1 failed review twice")), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(started_roles(&events), [Role::Worker, Role::Reviewer, Role::Implementor, Role::Reviewer]);
    assert!(doubts(&events).is_empty(), "a no verdict is not a warning: {events:?}");
    let stored = rows(&env, "SELECT role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(stored, [strings(&["worker", "1", "failure"]), strings(&["implementor", "2", "failure"])]);
}

#[tokio::test]
async fn a_rejecting_reviewer_still_fails_a_low_scoring_yes() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        worker_ret("a.txt"),
        reviewer_ret(false),
        worker_ret("a.txt"),
        reviewer_ret(false),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.1, false)).await;
    assert!(texts(&events).iter().any(|t| t.contains("task T1 failed review twice") && t.contains("off by one")), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(started_roles(&events), [Role::Worker, Role::Reviewer, Role::Implementor, Role::Reviewer]);
    assert_eq!(doubts(&events).len(), 2, "one warning per low-scoring yes: {events:?}");
    let stored = rows(&env, "SELECT role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(stored, [strings(&["worker", "1", "failure"]), strings(&["implementor", "2", "failure"])]);
}

// ---- slots ----

#[derive(Default)]
struct Fake {
    log: Mutex<Vec<String>>,
    fail_first: bool,
    refuse_start: bool,
}

impl TaskRunner for Fake {
    fn run<'a>(&'a self, _t: &'a mut Turn<'_>, _plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("run {} {:?} attempt {} fix {:?}", task.task.id, task.role, task.attempt, task.fix));
            let ok = !(self.fail_first && task.attempt == 1);
            let issue = Issue { severity: "blocker".into(), location: "a.txt:1".into(), text: "wrong".into() };
            TaskReport {
                ok,
                summary: "ran".into(),
                changed: vec![],
                review: Some(ReviewVerdict { approved: ok, issues: if ok { vec![] } else { vec![issue] } }),
                gate: None,
                deferred: Vec::new(),
            }
        })
    }
}

impl GitFlow for Fake {
    fn plan_start<'a>(&'a self, _t: &'a mut Turn<'_>, plan: &'a Plan) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.log.lock().unwrap().push(format!("start {}", plan.tasks.len()));
            if self.refuse_start { Err("the tree is dirty".into()) } else { Ok(()) }
        })
    }

    fn task_done<'a>(&'a self, _t: &'a mut Turn<'_>, _plan: &'a Plan, task: &'a RoutedTask, r: &'a TaskReport) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.log.lock().unwrap().push(format!("done {} {}", task.task.id, r.ok)) })
    }

    fn plan_done<'a>(&'a self, _t: &'a mut Turn<'_>, _plan: &'a Plan, reports: &'a [TaskReport]) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.log.lock().unwrap().push(format!("end {}", reports.len())) })
    }
}

async fn with_fake(fake: Arc<Fake>, tasks: Vec<Value>) -> (Vec<Event>, ScriptedProvider, Env) {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let provider = ScriptedProvider::new(vec![plan_call("p", "changes", tasks), done("planned")]);
    let f = fake.clone();
    let o = open(&env.home(), &env.root, provider.clone(), standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        let state = b.get::<WorkflowState>().unwrap();
        state.set_runner(f.clone());
        state.set_git(f);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    (events, provider, env)
}

#[tokio::test]
async fn an_installed_runner_and_git_flow_replace_the_default_and_see_every_step() {
    let fake = Arc::new(Fake::default());
    let (events, provider, _) = with_fake(fake.clone(), vec![task("T1", &["a.txt"]), task("T2", &["b.txt"])]).await;
    assert_eq!(
        *fake.log.lock().unwrap(),
        ["start 2", "run T1 Worker attempt 1 fix None", "done T1 true", "run T2 Worker attempt 1 fix None", "done T2 true", "end 2"]
    );
    assert_eq!(provider.remaining(), 0, "the default runner made no model call");
    assert!(errors(&events).is_empty(), "{events:?}");
}

async fn with_fake_waves(fake: Arc<Fake>, tasks: Vec<Value>, waves: Value) -> (Vec<Event>, ScriptedProvider, Env) {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({ "waves": waves })));
    let provider = ScriptedProvider::new(vec![plan_call("p", "changes", tasks), done("planned")]);
    let f = fake.clone();
    let o = open(&env.home(), &env.root, provider.clone(), standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        let state = b.get::<WorkflowState>().unwrap();
        state.set_runner(f.clone());
        state.set_git(f);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    (events, provider, env)
}

fn wave_notes(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| match e { Event::StatusNote { key, text } if key == "wave" => Some(text.clone()), _ => None }).collect()
}

#[tokio::test]
async fn a_plan_with_enough_tasks_runs_as_waves_through_the_installed_runner() {
    let fake = Arc::new(Fake::default());
    let mut second = task("T2", &["b.txt"]);
    second["after"] = json!(["T1"]);
    let (events, _, _) = with_fake_waves(fake.clone(), vec![task("T1", &["a.txt"]), second], json!({"enabled": true, "min_tasks": 2, "min_units": 1})).await;
    assert_eq!(
        *fake.log.lock().unwrap(),
        ["start 2", "run T1 Worker attempt 1 fix None", "done T1 true", "run T2 Worker attempt 1 fix None", "done T2 true", "end 2"]
    );
    assert_eq!(wave_notes(&events), ["wave W1 0/1", "wave W1 1/1", "wave W2 0/1", "wave W2 1/1", ""]);
    assert!(errors(&events).is_empty(), "{events:?}");
}

#[tokio::test]
async fn a_plan_below_min_tasks_runs_exactly_as_before_with_waves_enabled() {
    let fake = Arc::new(Fake::default());
    let (events, _, _) = with_fake_waves(fake.clone(), vec![task("T1", &["a.txt"]), task("T2", &["b.txt"])], json!({"enabled": true, "min_tasks": 4})).await;
    assert_eq!(
        *fake.log.lock().unwrap(),
        ["start 2", "run T1 Worker attempt 1 fix None", "done T1 true", "run T2 Worker attempt 1 fix None", "done T2 true", "end 2"]
    );
    assert!(wave_notes(&events).is_empty(), "no wave note below min_tasks: {events:?}");
}

#[tokio::test]
async fn the_fix_attempt_goes_to_an_installed_runner_as_implementor_with_the_issues() {
    let fake = Arc::new(Fake { fail_first: true, ..Default::default() });
    let (_, _, _) = with_fake(fake.clone(), vec![task("T1", &["a.txt"])]).await;
    let log = fake.log.lock().unwrap().clone();
    assert_eq!(log[1], "run T1 Worker attempt 1 fix None");
    assert_eq!(log[2], "run T1 Implementor attempt 2 fix Some([\"blocker a.txt:1: wrong\"])");
    assert_eq!(log[3], "done T1 true");
}

#[tokio::test]
async fn a_git_flow_that_refuses_to_start_stops_the_plan() {
    let fake = Arc::new(Fake { refuse_start: true, ..Default::default() });
    let (events, _, env) = with_fake(fake.clone(), vec![task("T1", &["a.txt"])]).await;
    assert_eq!(*fake.log.lock().unwrap(), ["start 1"]);
    assert!(texts(&events).iter().any(|t| t == "the tree is dirty"));
    let outcomes = rows(&env, "SELECT outcome FROM gate_decisions WHERE phase='plan'");
    assert_eq!(outcomes, [strings(&["aborted"])]);
}

// ---- the understanding ----

#[derive(Default)]
struct Slot(Mutex<Vec<(String, String)>>);

impl Understanding for Slot {
    fn set(&self, session: &SessionId, text: &str) {
        self.0.lock().unwrap().push((session.0.clone(), text.into()));
    }
}

#[tokio::test]
async fn the_understanding_goes_to_a_put_slot_and_else_to_the_memory_decision_log() {
    for with_slot in [true, false] {
        let env = Env::new();
        configure(&env.home(), false, "", None);
        let slot = Arc::new(Slot::default());
        let put = slot.clone();
        let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
        let o = open(&env.home(), &env.root, ScriptedProvider::new(script), standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
            if with_slot {
                b.put(Arc::new(UnderstandingSlot(put)));
            } else {
                assert!(b.get::<UnderstandingSlot>().is_some(), "memory installs the slot");
            }
        });
        let (mut front, handle) = (o.front, o.handle);
        let (session, _) = started(&mut front).await;
        run_turn(&mut front, "add the feature").await;
        finish(front, handle).await;
        let stored = rows(&env, "SELECT understanding FROM decisions");
        if with_slot {
            assert_eq!(*slot.0.lock().unwrap(), [(session.0.clone(), "change a".to_string())]);
            assert_eq!(stored, [strings(&["NULL"])]);
        } else {
            assert_eq!(stored, [strings(&["change a"])]);
        }
    }
}

// ---- prior failures ----

struct SeedFailure(Arc<teff_store::Db>);

impl Hook for SeedFailure {
    fn name(&self) -> &str {
        "seed-failure"
    }
    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::UserPrompt
    }
    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::UserPrompt { session, .. } = ev {
                let s = session.0.clone();
                self.0.submit(move |tx| {
                    tx.execute(
                        "INSERT INTO gate_decisions (id, session_id, turn, task_id, phase, attempt, verdict, weight, behaviour,
                         hard, soft, missing, conflicts, evidence_refs, evidence, outcome, created_at)
                         VALUES ('g1', ?1, 0, 'T9', 'review', 0, 'no', 0.1, 'proceed', '[]', '[]', '[]', '[]', '[]',
                         '{\"changed\":[\"a.txt\"]}', 'failure', 0)",
                        rusqlite::params![s],
                    )?;
                    Ok(())
                });
            }
            HookReply::default()
        })
    }
}

#[tokio::test]
async fn a_recorded_failure_on_the_same_path_raises_the_difficulty() {
    let env = Env::new();
    configure(&env.home(), false, "[routing.difficulty]\nprior_failure = 1.0\n", None);
    let script = vec![
        plan_call("p", "two changes", vec![task("T1", &["a.txt"]), task("T2", &["b.txt"])]),
        done("planned"),
        done("first done"),
        done("second done"),
    ];
    let o = open(&env.home(), &env.root, ScriptedProvider::new(script), standard(2, 0.9), vec![], Approvals::DenyAll, |b| {
        b.hook(Arc::new(SeedFailure(b.db().unwrap().clone())));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    assert_eq!(routed(&events), [("T1".to_string(), "implementor".to_string()), ("T2".to_string(), "worker".to_string())]);
}

#[tokio::test]
async fn routing_uses_each_tasks_own_confidence_not_the_plan_weight() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    // The first question of each shared card is the scope question; the rest are coverage (ADR 0025).
    let asked = Arc::new(AtomicUsize::new(0));
    let ask: Ask = Arc::new(move |use_, card, qs| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Coverage if !asked.fetch_add(1, Ordering::SeqCst).is_multiple_of(qs.len()) && card.text.contains("tricky") => noul(0.5, true),
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.95, true),
        _ => unsure(),
    });
    let mut tricky = task("T2", &["b.txt"]);
    tricky["steps"] = json!(["tricky change"]);
    let script = vec![
        plan_call("p", "two changes", vec![task("T1", &["a.txt"]), tricky]),
        done("planned"),
        done("first done"),
        done("second done"),
    ];
    let (events, _, _) = planned(&env, script, ask).await;
    let weight = events.iter().find_map(|e| if let Event::Gate { weight, .. } = e { Some(*weight) } else { None }).unwrap();
    assert!(weight >= 0.85, "the plan passes on its average: {weight}");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string()), ("T2".to_string(), "implementor".to_string())]);
}

#[tokio::test]
async fn the_fill_round_cap_comes_from_the_workflow_gate() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"max_fill_rounds": 1, "max_replans": 0}})));
    // The scope question leads each shared card, so the first answer of every card is the unsure one.
    let asked = Arc::new(AtomicUsize::new(0));
    let ask: Ask = Arc::new(move |use_, _, qs| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Coverage if asked.fetch_add(1, Ordering::SeqCst).is_multiple_of(qs.len()) => unsure(),
        Use::Coverage | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![
        plan_call("a", "change a", vec![eleven_requirements()]),
        done("planned"),
        plan_call("b", "change a", vec![eleven_requirements()]),
        done("investigated"),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, ask).await;
    let warning = events
        .iter()
        .find_map(|e| match e {
            Event::Text { kind: TextKind::Finding, text, .. } if text.starts_with("the gate has doubts about this plan; running it anyway") => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no warning: {events:?}"));
    assert!(warning.contains("missing scope"), "{warning}");
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Gate { .. })).count(), 3, "one fill round, then the plan runs, then the review");
    assert!(!events.iter().any(|e| matches!(e, Event::Text { kind: TextKind::Question, .. })), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    assert!(errors(&events).is_empty() && routed(&events).len() == 1);
}

// ---- unsure and the second ask ----

#[tokio::test]
async fn a_failed_difficulty_rating_routes_to_the_implementor() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let ask: Ask = Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Difficulty => panic!("the rating task dies"),
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![plan_call("p", "change a", vec![task("T1", &["docs/readme.md"])]), done("planned"), done("task done")];
    let (events, _, models) = planned(&env, script, ask).await;
    assert_eq!(routed(&events), [("T1".to_string(), "implementor".to_string())], "{events:?}");
    assert_eq!(models.roles().last(), Some(&Role::Implementor));
}

#[tokio::test]
async fn the_use_one_ask_equals_the_one_the_depth_oracle_makes() {
    let prompt = "add the feature to a.txt and b.txt";
    let record = |seen: Arc<Mutex<Vec<String>>>| -> Ask {
        Arc::new(move |use_, card, qs| match use_ {
            Use::NeedsPlan => {
                seen.lock().unwrap().push(format!("{:?} {}", qs, card.text));
                choice(2)
            }
            Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
            _ => unsure(),
        })
    };
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let in_pipeline = Arc::new(Mutex::new(Vec::new()));
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
    let o = open(&env.home(), &env.root, ScriptedProvider::new(script), record(in_pipeline.clone()), vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, prompt).await;
    finish(front, handle).await;
    let in_oracle = Arc::new(Mutex::new(Vec::new()));
    let f = record(in_oracle.clone());
    let asker = teff_gate::ask::Asker::scripted(Arc::new(move |use_, card, qs| qs.iter().map(|_| f(use_, card, qs)).collect()));
    let named = teff_core::plan_gate::named_paths(prompt, &env.root);
    teff_core::plan_gate::DepthOracle::classify(
        &teff_core::gate::oracles::AskerDepth::new(Arc::new(asker)),
        &teff_core::plan_gate::needs_plan_card(prompt, &named),
    );
    let (a, b) = (in_pipeline.lock().unwrap().clone(), in_oracle.lock().unwrap().clone());
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a, b, "the second ask is a cache hit only if the card and question are byte-equal");
}

// ---- the plan gate advises on soft doubts and ends the planning run itself ----

#[tokio::test]
async fn tool_calls_after_a_recorded_plan_are_not_run() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        tool_reply("", &[
            ("w", "write", json!({"path": "early.txt", "content": "early"})),
            ("again", "plan", json!({"summary": "change b", "tasks": [task("T1", &["a.txt"])]})),
        ]),
        tool_reply("", &[("w2", "write", json!({"path": "a.txt", "content": "later"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a stopped planning run must terminate");
    assert_eq!(not_run_count(&env), 2, "both calls get the reply");
    assert!(!env.root.join("early.txt").exists());
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Plan { .. })).count(), 1, "the second plan never ran");
    assert!(events.iter().any(|e| matches!(e, Event::Gate { .. })), "the gate ran: {events:?}");
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "later");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_recorded_plan_ends_the_run_without_a_stop_reply() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        tool_reply("", &[("sh", "shell", json!({"command": "echo ran > ran.txt"}))]),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "done"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a stopped planning run must terminate");
    let sent = requests_text(&provider);
    assert_eq!(sent.len(), 4, "plan call, one more call in the run, then the task's two: {sent:?}");
    assert!(sent[2].contains("Task T1: task T1"), "the call after the stop reply is the task's: {}", sent[2]);
    assert_eq!(not_run_count(&env), 1);
    assert!(!env.root.join("ran.txt").exists());
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "done");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn soft_doubts_run_the_plan_with_a_warning() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"max_fill_rounds": 0, "max_replans": 0}})));
    let ask: Ask = Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Coverage | Use::Scope => noul(0.3, false),
        Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "soft"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, ask),
    ).await.expect("a warned plan must terminate");
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Text { kind: TextKind::Finding, text, .. }
            if text.starts_with("the gate has doubts about this plan; running it anyway\n") && text.contains("doubt coverage")
    )), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Text { kind: TextKind::Question, .. })), "{events:?}");
    assert_eq!(routed(&events), [("T1".to_string(), "implementor".to_string())]);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "soft");
    let facts = rows(&env, "SELECT kind, detail FROM turn_facts WHERE tool = 'plan_gate'");
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0][0], "hook");
    assert!(facts[0][1].starts_with(r#"{"advisory":true,"weight":"#), "{facts:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_scored_doubt_shows_beside_an_unsure_one_of_the_same_check() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"max_fill_rounds": 0, "max_replans": 0}})));
    let coverage_asks = Arc::new(AtomicUsize::new(0));
    // One shared card: the scope question, then the two coverage questions (ADR 0025).
    let ask: Ask = Arc::new(move |use_, _, qs| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Coverage => match coverage_asks.fetch_add(1, Ordering::SeqCst) % qs.len() {
            0 => noul(0.9, true),
            1 => unsure(),
            _ => noul(0.3, false),
        },
        Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let mut two = task("T1", &["a.txt"]);
    two["requirements"] = json!(["it works", "it is tested"]);
    let script = vec![
        plan_call("p", "change a", vec![two]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "soft"}))]),
        done("task done"),
    ];
    let (events, _, _) = tokio::time::timeout(
        TURN, planned(&env, script, ask),
    ).await.expect("a warned plan must terminate");
    let warning = events
        .iter()
        .find_map(|e| match e {
            Event::Text { kind: TextKind::Finding, text, .. } if text.starts_with("the gate has doubts about this plan; running it anyway") => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no warning: {events:?}"));
    assert!(warning.contains("missing coverage"), "{warning}");
    assert!(warning.contains("doubt coverage"), "{warning}");
}

#[tokio::test]
async fn a_failed_hard_check_still_escalates() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"gate": {"max_fill_rounds": 0, "max_replans": 0}})));
    let script = vec![plan_call("p", "change a", vec![bad_task()]), done("planned")];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("an escalated plan must terminate");
    let question = events
        .iter()
        .find_map(|e| match e {
            Event::Text { kind: TextKind::Question, text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no question block: {events:?}"));
    assert!(question.contains("src/missing.rs"), "{question}");
    assert!(!texts(&events).iter().any(|t| t.contains("running it anyway")), "{events:?}");
    assert!(routed(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn plans_without_tasks_do_not_end_the_run() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        tool_reply("", &[("first", "plan", json!({"summary": "change a"}))]),
        plan_call("second", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "tasked"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a taskless plan must terminate");
    let first = tool_result(&provider, "first");
    assert!(!first.1 && first.0.starts_with("plan recorded (one line)"), "{first:?}");
    let second = tool_result(&provider, "second");
    assert!(!second.1 && second.0.starts_with("plan recorded (1 tasks)"), "the run went on to record the tasks: {second:?}");
    assert_eq!(not_run_count(&env), 0);
    assert_eq!(routed(&events), [("T1".to_string(), "worker".to_string())]);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "tasked");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

/// Hands the session agent's inbox to `Steer`, then runs the workflow pipeline.
struct Capture(Arc<Mutex<Option<InboxSender>>>);

impl Pipeline for Capture {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            *self.0.lock().unwrap() = Some(t.agent().inbox());
            WorkflowPipeline.turn(t, prompt).await
        })
    }
}

/// Queues one user message right after the first `plan` call.
struct Steer {
    inbox: Arc<Mutex<Option<InboxSender>>>,
    sent: AtomicBool,
}

impl Hook for Steer {
    fn name(&self) -> &str {
        "steer"
    }
    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        kind == HookKind::PostTool && tool == Some("plan")
    }
    fn run<'a>(&'a self, _ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if !self.sent.swap(true, Ordering::SeqCst)
                && let Some(inbox) = self.inbox.lock().unwrap().as_ref()
            {
                inbox.send("also do not touch b.txt".into());
            }
            HookReply::default()
        })
    }
}

#[tokio::test]
async fn a_queued_message_lets_the_next_reply_run() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        plan_call("revised", "change a only", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "steered"}))]),
        done("task done"),
    ];
    let provider = ScriptedProvider::new(script);
    let inbox = Arc::new(Mutex::new(None));
    let (capture, steer) = (inbox.clone(), inbox);
    let o = open(&env.home(), &env.root, provider.clone(), standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        b.pipeline(Arc::new(Capture(capture)));
        b.hook(Arc::new(Steer { inbox: steer, sent: AtomicBool::new(false) }));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = tokio::time::timeout(TURN, run_turn(&mut front, "add the feature"))
        .await
        .expect("a steered planning run must terminate");
    finish(front, handle).await;
    assert!(requests_text(&provider)[1].contains("message from the user: also do not touch b.txt"));
    let revised = tool_result(&provider, "revised");
    assert!(!revised.1 && revised.0.starts_with("plan recorded (1 tasks)"), "{revised:?}");
    assert_eq!(not_run_count(&env), 0);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Plan { .. })).count(), 2);
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "steered");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn a_later_taskless_plan_in_one_batch_keeps_the_run_open() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    std::fs::write(env.root.join("r.txt"), "hello").unwrap();
    let script = vec![
        tool_reply("", &[
            ("a", "plan", json!({"summary": "change a", "tasks": [task("T1", &["a.txt"])]})),
            ("b", "plan", json!({"summary": "change a, take two"})),
        ]),
        tool_reply("", &[("rd", "read", json!({"path": "r.txt"}))]),
        done("stopping"),
        plan_call("n", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "open"}))]),
        done("task done"),
    ];
    let (events, provider, _) = tokio::time::timeout(
        TURN, planned(&env, script, standard(2, 0.9)),
    ).await.expect("a mixed plan batch must terminate");
    let read = tool_result(&provider, "rd");
    assert_ne!(read.0, NOT_RUN, "the call after a taskless last plan runs");
    assert_eq!(not_run_count(&env), 0);
    assert!(requests_text(&provider)[3].contains("call the plan tool now with"));
    let nudged = tool_result(&provider, "n");
    assert!(!nudged.1 && nudged.0.starts_with("plan recorded (1 tasks)"), "{nudged:?}");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "open");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
}

#[tokio::test]
async fn task_runs_store_every_message() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let script = vec![
        plan_call("p", "change a", vec![task("T1", &["a.txt"])]),
        done("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "stored"}))]),
        done("task done"),
    ];
    let (events, provider, _) = planned(&env, script, standard(2, 0.9)).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(provider.remaining(), 0);
    let stored = rows(&env, "SELECT turn, seq, role FROM messages ORDER BY turn, seq");
    let count = |role: &str| stored.iter().filter(|r| r[2] == role).count();
    assert_eq!(count("user"), 2, "the prompt and the task brief: {stored:?}");
    assert_eq!(count("tool"), 2, "the plan result and the write result: {stored:?}");
    assert_eq!(count("assistant"), 4, "{stored:?}");
    let seqs: Vec<&str> = stored.iter().map(|r| r[1].as_str()).collect();
    let want: Vec<String> = (0..stored.len()).map(|i| i.to_string()).collect();
    assert_eq!(seqs, want.iter().map(String::as_str).collect::<Vec<_>>(), "one numbering across the turn");
}

#[test]
fn a_blank_command_is_dropped() {
    let mut t = task("T1", &["a.txt"]);
    t["commands"] = json!(["  ", "", "make docs", " \t "]);
    let tasks = teff_core::workflow::parse_tasks(&json!([t])).unwrap();
    assert_eq!(tasks[0].commands, ["make docs"]);

    // A task left with no command and no write set is still the plan gate's to refuse.
    let mut t = task("T1", &[]);
    t["commands"] = json!(["  "]);
    let tasks = teff_core::workflow::parse_tasks(&json!([t])).unwrap();
    assert!(tasks[0].commands.is_empty() && tasks[0].write_set.is_empty());
}

/// A task whose steps are empty and whose commands the harness runs, with `check` as its verification.
fn harness_task(id: &str, write_set: &[&str], commands: &[&str], check: &str) -> Value {
    json!({
        "id": id, "title": format!("task {id}"), "steps": [], "write_set": write_set,
        "commands": commands, "verification": [check], "requirements": ["it works"], "files": [], "est_lines": 20
    })
}

fn git_out(root: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Two tasks in a git project with a bare `origin`: T1's check passes only once T2 writes `marker.txt`.
async fn deferred_git_plan(commit: &str, second_marks: bool) -> Option<(Vec<Event>, Env, std::path::PathBuf)> {
    let env = Env::new();
    git_out(&env.root, &["init", "-b", "main"])?;
    git_out(&env.root, &["config", "user.name", "Test"])?;
    git_out(&env.root, &["config", "user.email", "test@example.invalid"])?;
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git_out(&env.root, &["add", "initial.rs"])?;
    git_out(&env.root, &["commit", "-m", "chore: initial"])?;
    let remote = env.tmp.path().join("remote.git");
    std::fs::create_dir(&remote).unwrap();
    git_out(&remote, &["init", "--bare"])?;
    git_out(&env.root, &["remote", "add", "origin", remote.to_str().unwrap()])?;
    let workflow = json!({"git": {"commit": commit, "push": "auto", "dirty_tree": "continue", "protect": [], "push_kinds": {"main": true, "unit": true}}});
    configure(&env.home(), false, "", Some(workflow));
    let second = if second_marks { "marker.txt" } else { "b.txt" };
    let (mut t1, t2) = (task("T1", &["a.txt"]), task("T2", &[second]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "add search support", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        reviewer_ret(true),
        tool_reply("", &[("w2", "write", json!({"path": second, "content": "m"}))]),
        worker_ret(second),
        reviewer_ret(true),
    ];
    let (events, _) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    Some((events, env, remote))
}

fn commit_count(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::Commit { .. })).count()
}

#[tokio::test]
async fn a_failing_deferred_check_does_not_commit() {
    // The control: the check passes, T1 is committed after it and the branch is pushed.
    let Some((events, _env, remote)) = deferred_git_plan("per_task", true).await else { return };
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(commit_count(&events), 2, "T2 at its end, T1 once its check passed");
    assert_ne!(git_out(&remote, &["for-each-ref", "refs/heads"]).unwrap_or_default(), "", "the branch was pushed");

    for (commit, commits) in [("per_plan", 0), ("per_task", 1)] {
        let Some((events, env, remote)) = deferred_git_plan(commit, false).await else { return };
        let wanted = format!("task T1's check still fails after the last task: {}", marker_check());
        let errs: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                Event::Text { kind: TextKind::Error, text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(errs.iter().any(|t| t.starts_with(&wanted)), "{commit}: {errs:?}");
        assert_eq!(commit_count(&events), commits, "{commit}: only T2 may be committed, at its own end");
        let tracked = git_out(&env.root, &["ls-tree", "-r", "--name-only", "HEAD"]).unwrap_or_default();
        assert!(!tracked.contains("a.txt"), "{commit}: T1 was not committed: {tracked}");
        assert_eq!(git_out(&remote, &["for-each-ref", "refs/heads"]).unwrap_or_default(), "", "{commit}: nothing was pushed");
        let stored = rows(&env, "SELECT task_id, outcome FROM routing_outcomes ORDER BY task_id");
        assert_eq!(stored, [strings(&["T1", "failure"]), strings(&["T2", "success"])], "{commit}");
        assert_eq!(rows(&env, "SELECT DISTINCT outcome FROM gate_decisions WHERE task_id = 'T1' AND outcome IS NOT NULL"), [strings(&["failure"])], "{commit}");
    }
}

#[tokio::test]
async fn a_task_emptied_by_dropping_is_skipped() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let emptied = harness_task("T1", &[], &["git status"], "git status");
    let mut edits = task("T2", &["a.txt"]);
    edits["verification"] = json!(["git status"]);
    let script = vec![
        plan_call("p", "two tasks", vec![emptied, edits]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        done("T2 done"),
    ];
    let (events, _, _) = tokio::time::timeout(TURN, planned(&env, script, standard(2, 0.9)))
        .await
        .expect("the turn ended");
    let all = texts(&events);
    assert_eq!(all.iter().filter(|t| t.starts_with("T1: skipped")).count(), 1, "one warning line: {all:?}");
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "a", "the task with edits still ran");
    assert_eq!(rows(&env, "SELECT task_id, outcome FROM routing_outcomes"), [strings(&["T2", "success"])], "T1 never ran");
}

#[tokio::test]
async fn a_commands_only_early_task_defers() {
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let first = harness_task("T1", &["a.txt"], &["echo a > a.txt"], marker_check());
    let script = vec![
        plan_call("p", "make a, then mark", vec![first, task("T2", &["marker.txt"])]),
        done("planned"),
        tool_reply("", &[("w2", "write", json!({"path": "marker.txt", "content": "m"}))]),
        worker_ret("marker.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let all = texts(&events);
    assert!(errors(&events).is_empty() && !all.iter().any(|t| t.contains("failed review") || t.contains("still fails")), "{all:?}");
    let warning = format!("task T1: its check failed; it runs again after the last task: {}", marker_check());
    assert_eq!(all.iter().filter(|t| **t == warning).count(), 1, "one warning: {all:?}");
    assert_eq!(provider.remaining(), 0);
    assert_eq!(started_roles(&events), [Role::Worker, Role::Reviewer], "T1 had no writer and no reviewer");
    let stored = rows(&env, "SELECT task_id, outcome FROM routing_outcomes ORDER BY task_id");
    assert_eq!(stored, [strings(&["T1", "success"]), strings(&["T2", "success"])]);
}

#[tokio::test]
async fn per_plan_review_defers() {
    let env = Env::new();
    configure(&env.home(), false, "", Some(json!({"review": {"when": "per_plan"}})));
    let (mut t1, t2) = (task("T1", &["a.txt"]), task("T2", &["marker.txt"]));
    t1["verification"] = json!([marker_check()]);
    let script = vec![
        plan_call("p", "change a, then mark", vec![t1, t2]),
        done("planned"),
        tool_reply("", &[("w1", "write", json!({"path": "a.txt", "content": "a"}))]),
        worker_ret("a.txt"),
        tool_reply("", &[("w2", "write", json!({"path": "marker.txt", "content": "m"}))]),
        worker_ret("marker.txt"),
        reviewer_ret(true),
    ];
    let (events, provider) = subagent_turn(&env, script, review_answer(0.9, true)).await;
    let all = texts(&events);
    assert!(errors(&events).is_empty() && !all.iter().any(|t| t.contains("failed review") || t.contains("still fails")), "{all:?}");
    let warning = format!("task T1: its check failed; it runs again after the last task: {}", marker_check());
    assert_eq!(all.iter().filter(|t| **t == warning).count(), 1, "one warning: {all:?}");
    assert_eq!(provider.remaining(), 0, "no fix attempt");
    assert_eq!(started_roles(&events), [Role::Worker, Role::Worker, Role::Reviewer], "one reviewer for the plan");
}
