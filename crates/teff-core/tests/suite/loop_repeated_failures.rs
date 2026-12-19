//! Repeated failures stop a turn without making another model request.

use crate::loop_common;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::agent::{AgentOutcome, AgentSpec, MAX_REPEAT_FAILURES};
use teff_core::engine::{EngineError, Pipeline, Turn, WriteCheck};
use teff_core::facts::Facts;
use teff_core::hooks::{HookDecision, HookKind, HookReply};
use teff_core::protocol::{AgentId, Event, Role, ToolStatus};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{
    Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput,
};
use teff_provider::{Part, StopReason, StreamEvent};

type Outcomes = Arc<Mutex<Vec<Result<AgentOutcome, String>>>>;

struct Capture {
    outcomes: Outcomes,
    child: bool,
}

impl Pipeline for Capture {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = if self.child {
                let spec = AgentSpec {
                    role: Role::Worker,
                    info: AgentInfo {
                        role: Role::Worker,
                        depth: 1,
                        writes: false,
                        mcp: vec![],
                        skills: None,
                    },
                    session: t.agent().session().clone(),
                    agent: Some(AgentId("failure-worker".into())),
                    write_set: None,
                };
                let prefix = t.agent().context().prefix().clone();
                t.spawn_agent(spec, prefix).run(prompt, t.io()).await
            } else {
                let (agent, io) = t.split();
                agent.run(prompt, io).await
            };
            self.outcomes
                .lock()
                .unwrap()
                .push(result.as_ref().cloned().map_err(ToString::to_string));
            result.map(|_| ())
        })
    }
}

fn calls(names: &[&str]) -> Vec<StreamEvent> {
    let calls: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(i, name)| (format!("c{i}"), *name))
        .collect();
    tool_reply(
        "",
        &calls
            .iter()
            .map(|(id, name)| (id.as_str(), *name, json!({})))
            .collect::<Vec<_>>(),
    )
}

async fn exercise(
    replies: Vec<Vec<StreamEvent>>,
    child: bool,
) -> (Vec<Event>, Result<AgentOutcome, String>, usize, Vec<Value>) {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[permissions]\nmode='auto'\nask=[]\n",
    )
    .unwrap();
    std::fs::write(env.root.join("a.txt"), "old").unwrap();
    let script = ScriptedProvider::new(replies);
    let outcomes: Outcomes = Arc::default();
    let captured = outcomes.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |b| {
            b.tools(Arc::new(Tools(vec![Arc::new(FailureTool {
                def: ToolDef {
                    name: "flaky".into(),
                    description: String::new(),
                    schema: json!({}),
                    read_only: true,
                },
                mode: "output",
                limit: None,
            })])));
            b.pipeline(Arc::new(Capture {
                outcomes: captured,
                child,
            }));
        },
    );
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let facts = Facts::new(Arc::new(env.db()))
        .for_turn(&session, 1)
        .unwrap();
    let stops = facts
        .into_iter()
        .filter(|f| f.fact.tool.as_deref() == Some("turn_stop"))
        .map(|f| f.fact.detail.unwrap())
        .collect();
    let result = outcomes.lock().unwrap().remove(0);
    (events, result, script.requests().len(), stops)
}

fn assert_stopped(events: &[Event], outcome: &AgentOutcome, stops: &[Value], tool: &str) {
    assert_eq!(outcome.stop, StopReason::Other("repeated_failure".into()));
    assert!(!outcome.cancelled);
    assert!(events.iter().any(
        |e| matches!(e, Event::Status { verb, target, reason: None, .. }
        if verb == "stopped:" && target == &format!("{tool} failed 8 times in a row"))
    ));
    assert_eq!(
        stops,
        [json!({"reason": "repeated_failure", "tool": tool, "count": 8})]
    );
}

#[tokio::test]
async fn loop_eight_failures_stop_after_eighth_reply_with_status_and_fact() {
    assert_eq!(MAX_REPEAT_FAILURES, 8);
    let mut replies: Vec<_> = (0..8).map(|_| calls(&["missing"])).collect();
    replies.push(text_reply("ninth request must not happen"));
    let (events, outcome, requests, stops) = exercise(replies, false).await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 8);
    assert_eq!(outcome.tool_calls, 8);
    assert_stopped(&events, &outcome, &stops, "missing");
}

struct FailureTool {
    def: ToolDef,
    mode: &'static str,
    limit: Option<u32>,
}

impl Tool for FailureTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }
    fn repeat_limit(&self) -> Option<u32> {
        self.limit
    }
    fn target(&self, _: &Value) -> String {
        "fixture".into()
    }
    fn actions(&self, _: &Value, _: &ToolCx) -> Result<Vec<Action>, ActionError> {
        match self.mode {
            "invalid" => Err(ActionError::Invalid("bad arguments".into())),
            "guard" => Err(ActionError::Refused {
                reason: "guard refusal".into(),
            }),
            _ => Ok(vec![Action::new(ActionKind::Write, "fixture")]),
        }
    }
    fn call<'a>(&'a self, input: Value, _: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            if input.get("ok").and_then(Value::as_bool) == Some(true) {
                ToolOutput::ok("recovered")
            } else {
                ToolOutput::failed("tool failure")
            }
        })
    }
}

struct RefuseWrite;
impl WriteCheck for RefuseWrite {
    fn check<'a>(
        &'a self,
        _: &'a str,
        _: &'a Value,
        _: &'a [Action],
        _: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Err("write refused".into()) })
    }
}

#[tokio::test]
async fn loop_all_error_result_paths_count_as_failures() {
    for mode in ["output", "invalid", "guard", "check", "denial", "headless"] {
        let env = Env::new();
        std::fs::create_dir_all(env.home()).unwrap();
        std::fs::write(
            env.home().join("config.toml"),
            format!(
                "[plan]\nenforce=false\n[permissions]\nmode='{}'\nask=[]\n",
                if mode == "headless" { "manual" } else { "auto" }
            ),
        )
        .unwrap();
        let script = ScriptedProvider::new((0..9).map(|_| calls(&["failure"])).collect());
        let outcomes: Outcomes = Arc::default();
        let captured = outcomes.clone();
        let (mut front, handle) =
            engine_with(&env.root, script.clone(), Approvals::DenyAll, move |b| {
                b.tools(Arc::new(Tools(vec![Arc::new(FailureTool {
                    def: ToolDef {
                        name: "failure".into(),
                        description: String::new(),
                        schema: json!({}),
                        read_only: false,
                    },
                    mode,
                    limit: None,
                })])));
                b.pipeline(Arc::new(Capture {
                    outcomes: captured,
                    child: false,
                }));
                if mode == "check" {
                    b.write_check(Arc::new(RefuseWrite));
                }
                if mode == "denial" {
                    b.hook(FnHook::new("refuse", &[HookKind::PreTool], |_| HookReply {
                        decision: Some(HookDecision::Deny),
                        reason: Some("hook refusal".into()),
                        ..Default::default()
                    }));
                }
            });
        let (session, _) = started(&mut front).await;
        run_turn(&mut front, "go").await;
        finish(front, handle).await;
        let expected = if mode == "headless" { 3 } else { 8 };
        assert_eq!(script.requests().len(), expected, "{mode}");
        let stop = if mode == "headless" {
            StopReason::Other("denied_repeat".into())
        } else {
            StopReason::Other("repeated_failure".into())
        };
        assert_eq!(
            outcomes.lock().unwrap()[0].as_ref().unwrap().stop,
            stop,
            "{mode}"
        );
        let rows = env
            .db()
            .read(|c| teff_store::rows::tool_calls(c, &session.0))
            .unwrap();
        assert_eq!(rows.len(), expected);
        assert!(
            rows.iter().all(|r| r.status
                == if matches!(mode, "denial" | "guard" | "headless") {
                    "denied"
                } else {
                    "failed"
                }),
            "{mode}"
        );
    }
}

#[tokio::test]
async fn loop_seven_failures_allow_recovery() {
    let mut replies: Vec<_> = (0..7).map(|_| calls(&["missing"])).collect();
    replies.push(text_reply("recovered"));
    let (_, outcome, requests, stops) = exercise(replies, false).await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 8);
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.text, "recovered");
    assert!(stops.is_empty());
}

#[tokio::test]
async fn loop_eight_failures_in_one_reply_stop() {
    let (events, outcome, requests, stops) = exercise(
        vec![calls(&["missing"; 8]), text_reply("unreachable")],
        false,
    )
    .await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 1);
    assert_eq!(outcome.tool_calls, 8);
    assert_stopped(&events, &outcome, &stops, "missing");
}

#[tokio::test]
async fn loop_short_runs_and_different_tool_failures_do_not_stop() {
    for names in [
        vec!["missing", "missing", "echo", "missing"],
        vec!["missing", "other", "missing"],
        [&["missing"; 7][..], &["other"], &["missing"; 7]].concat(),
    ] {
        let (_, outcome, requests, stops) =
            exercise(vec![calls(&names), text_reply("recovered")], false).await;
        let outcome = outcome.unwrap();
        assert_eq!(requests, 2);
        assert_eq!(outcome.stop, StopReason::EndTurn);
        assert!(stops.is_empty());
    }
}

fn stated_plan() -> Vec<StreamEvent> {
    tool_reply("", &[("seed", "plan", json!({"summary":"change a.txt"}))])
}

struct TurnRuns {
    outcomes: Outcomes,
    runs: usize,
}

impl Pipeline for TurnRuns {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            for _ in 0..self.runs {
                let (agent, io) = t.split();
                let result = agent.run(prompt.clone(), io).await;
                self.outcomes.lock().unwrap()
                    .push(result.as_ref().cloned().map_err(ToString::to_string));
                result?;
            }
            Ok(())
        })
    }
}

async fn exercise_limited(
    replies: Vec<Vec<StreamEvent>>,
    same_turn: bool,
) -> (Vec<Event>, Vec<AgentOutcome>, usize, Vec<Value>) {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n",
    )
    .unwrap();
    let script = ScriptedProvider::new(replies);
    let outcomes: Outcomes = Arc::default();
    let captured = outcomes.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |b| {
            b.tools(Arc::new(Tools(vec![Arc::new(FailureTool {
                def: ToolDef {
                    name: "limited".into(),
                    description: String::new(),
                    schema: json!({}),
                    read_only: true,
                },
                mode: "output",
                limit: Some(3),
            })])));
            b.pipeline(Arc::new(TurnRuns {
                outcomes: captured,
                runs: if same_turn { 2 } else { 1 },
            }));
        },
    );
    let (session, _) = started(&mut front).await;
    let turns = if same_turn { 1 } else { 2 };
    let mut events = Vec::new();
    for _ in 0..turns {
        events.extend(run_turn(&mut front, "go").await);
    }
    finish(front, handle).await;
    let facts = Facts::new(Arc::new(env.db()));
    let mut stops = Vec::new();
    for turn in 1..=turns {
        stops.extend(facts.for_turn(&session, turn).unwrap().into_iter()
            .filter(|f| f.fact.tool.as_deref() == Some("turn_stop"))
            .map(|f| f.fact.detail.unwrap()));
    }
    let results = std::mem::take(&mut *outcomes.lock().unwrap())
        .into_iter().map(Result::unwrap).collect();
    (events, results, script.requests().len(), stops)
}

#[tokio::test]
async fn loop_failure_counter_persists_across_runs_of_one_turn() {
    let (events, outcomes, requests, stops) = exercise_limited(vec![
        calls(&["limited"; 2]),
        text_reply("continue in the next run"),
        calls(&["limited"; 2]),
        text_reply("must not be requested"),
    ], true).await;
    assert_eq!(requests, 3);
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].stop, StopReason::EndTurn);
    assert_eq!(outcomes[0].tool_calls, 2);
    assert_eq!(outcomes[1].tool_calls, 1);
    assert_eq!(outcomes[1].stop, StopReason::Other("repeated_failure".into()));
    assert!(events.iter().any(|e| matches!(e, Event::Status { verb, target, reason: None, .. }
        if verb == "stopped:" && target == "limited failed 3 times in a row")));
    assert_eq!(stops, [json!({"reason": "repeated_failure", "tool": "limited", "count": 3})]);
}

#[tokio::test]
async fn loop_failure_counter_resets_on_a_new_turn() {
    let (_, outcomes, requests, stops) = exercise_limited(vec![
        calls(&["limited"; 2]),
        text_reply("first turn"),
        calls(&["limited"; 2]),
        text_reply("next turn"),
    ], false).await;
    assert_eq!(requests, 4);
    assert_eq!(outcomes.len(), 2);
    assert!(outcomes.iter().all(|o| o.stop == StopReason::EndTurn && o.tool_calls == 2));
    assert!(stops.is_empty());
}

#[tokio::test]
async fn loop_different_tool_failure_restarts_at_one() {
    for failures in [7, 8] {
        let names = [&["missing"; 7][..], &vec!["other"; failures]].concat();
        let (events, outcome, requests, stops) =
            exercise(vec![calls(&names), text_reply("recovered")], false).await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.tool_calls, (7 + failures) as u32);
        if failures == 8 {
            assert_eq!(requests, 1);
            assert_stopped(&events, &outcome, &stops, "other");
        } else {
            assert_eq!(requests, 2);
            assert_eq!(outcome.stop, StopReason::EndTurn);
            assert!(stops.is_empty());
        }
    }
}

fn plan_failures_with_reads(count: usize) -> Vec<Vec<StreamEvent>> {
    let mut replies = Vec::new();
    for i in 0..count {
        replies.push(tool_reply(
            "",
            &[("repeat", "plan", json!({"summary":"change a.txt"}))],
        ));
        if i + 1 < count {
            replies.push(tool_reply("", &[("read", "read", json!({"path":"a.txt"}))]));
        }
    }
    replies
}

#[tokio::test]
async fn loop_three_plan_failures_with_two_reads_stop() {
    let mut replies = vec![stated_plan()];
    replies.extend(plan_failures_with_reads(3));
    replies.push(text_reply("must not be requested"));
    let (events, outcome, requests, stops) = exercise(replies, false).await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 6);
    assert_eq!(outcome.tool_calls, 6);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                Event::ToolFinished {
                    status: ToolStatus::Ok,
                    ..
                }
            ))
            .count(),
        3
    );
    assert_eq!(outcome.stop, StopReason::Other("repeated_failure".into()));
    assert!(!outcome.cancelled);
    assert!(events.iter().any(|e| matches!(e, Event::Status { verb, target, reason: None, .. }
        if verb == "stopped:" && target == "plan failed 3 times in a row")));
    assert_eq!(stops, [json!({"reason": "repeated_failure", "tool": "plan", "count": 3})]);
}

#[tokio::test]
async fn loop_two_plan_failures_with_reads_can_recover_by_editing() {
    let mut replies = vec![stated_plan()];
    replies.extend(plan_failures_with_reads(2));
    replies.push(tool_reply(
        "",
        &[(
            "edit",
            "edit",
            json!({"path":"a.txt","old":"old","new":"new"}),
        )],
    ));
    replies.push(text_reply("changed a.txt"));
    let (events, outcome, requests, stops) = exercise(replies, false).await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 6);
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.text, "changed a.txt");
    assert!(events.iter().any(|e| matches!(e, Event::Diff { path, old, new } if path == "a.txt" && old == "old" && new == "new")));
    assert!(stops.is_empty());
}

#[tokio::test]
async fn loop_success_of_tracked_read_only_tool_resets_its_failures() {
    for after in [1, 7, 8] {
        let replies = vec![
            calls(&["flaky"; 7]),
            tool_reply("", &[("recover", "flaky", json!({"ok":true}))]),
            calls(&vec!["flaky"; after]),
            text_reply("recovered"),
        ];
        let (events, outcome, requests, stops) = exercise(replies, false).await;
        let outcome = outcome.unwrap();
        assert!(events.iter().any(|e| matches!(e, Event::ToolFinished { call, status: ToolStatus::Ok, .. } if call.0 == "recover")));
        if after == 8 {
            assert_eq!(requests, 3);
            assert_stopped(&events, &outcome, &stops, "flaky");
        } else {
            assert_eq!(requests, 4);
            assert_eq!(outcome.stop, StopReason::EndTurn);
            assert!(stops.is_empty());
        }
    }
}

#[tokio::test]
async fn loop_successful_mutation_of_another_tool_resets_failures() {
    let replies = vec![
        stated_plan(),
        calls(&["missing"; 7]),
        tool_reply(
            "",
            &[(
                "edit",
                "edit",
                json!({"path":"a.txt","old":"old","new":"new"}),
            )],
        ),
        calls(&["missing"; 7]),
        text_reply("recovered"),
    ];
    let (events, outcome, requests, stops) = exercise(replies, false).await;
    let outcome = outcome.unwrap();
    assert_eq!(requests, 5);
    assert!(events.iter().any(|e| matches!(e, Event::ToolFinished { call, status: ToolStatus::Ok, .. } if call.0 == "edit")));
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert!(stops.is_empty());
}

#[tokio::test]
async fn loop_read_only_shell_preserves_failures_but_mutating_shell_resets() {
    for mutating in [false, true] {
        let command = match (cfg!(windows), mutating) {
            (true, false) => "Get-Content a.txt",
            (false, false) => "cat a.txt",
            (true, true) => "Set-Content a.txt new",
            (false, true) => "printf new > a.txt",
        };
        let replies = vec![
            stated_plan(),
            calls(&["missing"; 7]),
            tool_reply("", &[("shell", "shell", json!({"command":command}))]),
            calls(&["missing"; 7]),
            text_reply("recovered"),
        ];
        let (events, outcome, requests, stops) = exercise(replies, false).await;
        let outcome = outcome.unwrap();
        assert!(events.iter().any(|e| matches!(e, Event::ToolFinished { call, status: ToolStatus::Ok, .. } if call.0 == "shell")), "{events:?}");
        if mutating {
            assert_eq!(requests, 5);
            assert_eq!(outcome.stop, StopReason::EndTurn);
            assert!(stops.is_empty());
        } else {
            assert_eq!(requests, 4);
            assert_stopped(&events, &outcome, &stops, "missing");
        }
    }
}

#[tokio::test]
async fn loop_alternating_failures_still_hit_the_model_call_cap() {
    let env = Env::new();
    let script = ScriptedProvider::new(
        (0..61)
            .map(|i| calls(&[if i % 2 == 0 { "a" } else { "b" }]))
            .collect(),
    );
    let (mut front, handle) = teff_core::testing::engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 60);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Error { message } if message.contains("capped at 60")))
    );
}

#[tokio::test]
async fn loop_subagent_returns_failure_reason_to_its_parent() {
    let replies = (0..9).map(|_| calls(&["missing"])).collect();
    let (events, result, requests, stops) = exercise(replies, true).await;
    assert_eq!(
        result.unwrap_err(),
        "stopped: missing failed 8 times in a row"
    );
    assert_eq!(requests, 8);
    assert_eq!(
        stops,
        [json!({"reason":"repeated_failure", "tool":"missing", "count":8})]
    );
    assert!(events.iter().any(|e| matches!(e, Event::Error { message } if message.contains("missing") && message.contains("8 times"))));
}

#[tokio::test]
async fn loop_remaining_batch_calls_are_paired_without_execution_after_stop() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        calls(&[
            "missing", "missing", "missing", "missing", "missing", "missing", "missing", "missing",
            "echo",
        ]),
        text_reply("next turn"),
    ]);
    let (mut front, handle) = teff_core::testing::engine_pair(&env.root, script.clone());
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ToolStarted { tool, .. } if tool == "echo"))
    );
    run_turn(&mut front, "again").await;
    finish(front, handle).await;
    let messages = read_session(&env.db(), &session);
    let parts = teff_core::facts::codec::from_blocks(
        messages
            .iter()
            .find(|m| m.role == "tool")
            .unwrap()
            .blocks
            .as_ref()
            .unwrap(),
        std::path::Path::new(""),
    )
    .unwrap();
    assert_eq!(parts.len(), 9);
    assert!(matches!(&parts[8], Part::ToolResult { id, is_error: true, .. } if id == "c8"));
    assert_eq!(script.requests().len(), 2);
}
