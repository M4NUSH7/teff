use crate::config_common;
use crate::loop_common;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::agent::{AgentOutcome, AgentSpec};
use teff_core::config::OutputCfg;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::facts::{FactKind, Facts};
use teff_core::models::{Models, RoleModels};
use teff_core::output::{CONTINUE_TEXT, continue_allowed, role_max_output, strip_narration};
use teff_core::protocol::{Event, Op, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{
    ScriptedProvider, Step, engine_pair, engine_with, text_reply, tool_reply,
};
use teff_core::tool::AgentInfo;
use teff_provider::{ChatRequest, Message, Part, StopReason, StreamEvent};

fn signed_thinking(text: &str) -> Part {
    Part::Thinking {
        text: Some(text.into()),
        opaque: Some(teff_provider::Opaque {
            format: teff_provider::WireFormat::ChatCompletions,
            raw: r#"{ "signature": "exact bytes" }"#.into(),
        }),
    }
}

fn text_of(message: &Message) -> String {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn history(request: &ChatRequest) -> &[Message] {
    &request.messages[..request.messages.len() - 1]
}

fn configure(env: &Env, output: Value) {
    env.without_plan();
    std::fs::write(
        env.home().join("workflow.json"),
        json!({"output": output}).to_string(),
    )
    .unwrap();
}

fn capped(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(text.into()),
        StreamEvent::Done {
            stop: StopReason::MaxTokens,
            model_served: None,
        },
    ]
}

fn turn_details(env: &Env, session: &SessionId) -> Vec<Value> {
    Facts::new(Arc::new(env.db()))
        .for_turn(session, 1)
        .unwrap()
        .into_iter()
        .filter(|row| row.fact.kind == FactKind::Turn)
        .filter_map(|row| row.fact.detail)
        .collect()
}

struct RolePipeline {
    role: Role,
    probe: bool,
    outcomes: Arc<Mutex<Vec<AgentOutcome>>>,
}

impl Pipeline for RolePipeline {
    fn turn<'a>(
        &'a self,
        turn: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let prefix = turn.agent().context().prefix().clone();
            let mut agent = turn.spawn_agent(
                AgentSpec {
                    role: self.role,
                    info: AgentInfo {
                        role: self.role,
                        depth: 0,
                        writes: false,
                        mcp: Vec::new(),
                        skills: None,
                    },
                    session: turn.session().clone(),
                    agent: None,
                    write_set: None,
                },
                prefix,
            );
            if self.probe {
                agent.probe("probe", turn.io()).await?;
            }
            let result = agent.run(prompt, turn.io()).await?;
            agent.finish_turn(turn.number(), result.cancelled);
            self.outcomes.lock().unwrap().push(result);
            Ok(())
        })
    }
}

#[test]
fn caps_cover_all_roles_catalogue_limits_and_continue_bounds() {
    let mut cfg = OutputCfg::default();
    for role in [
        Role::Orchestrator,
        Role::Implementor,
        Role::Worker,
        Role::Reviewer,
        Role::Utility,
    ] {
        for (cap, catalogue, expected) in [
            (0, None, None),
            (0, Some(900), Some(900)),
            (1000, Some(900), Some(900)),
            (800, Some(900), Some(800)),
            (800, None, Some(800)),
            (800, Some(0), Some(0)),
        ] {
            cfg.max_output = teff_core::config::MaxOutput {
                orchestrator: cap,
                implementor: cap,
                worker: cap,
                reviewer: cap,
                utility: cap,
            };
            assert_eq!(role_max_output(&cfg, role, catalogue), expected, "{role:?}");
        }
        assert_eq!(continue_allowed(&cfg, role, 0), role == Role::Implementor);
        assert!(!continue_allowed(&cfg, role, cfg.continue_max));
    }
    cfg.continue_max = 0;
    assert!(!continue_allowed(&cfg, Role::Implementor, 0));
    cfg.max_output = teff_core::config::MaxOutput {
        orchestrator: 111,
        implementor: 222,
        worker: 333,
        reviewer: 444,
        utility: 555,
    };
    for (role, cap) in [
        (Role::Orchestrator, 111),
        (Role::Implementor, 222),
        (Role::Worker, 333),
        (Role::Reviewer, 444),
        (Role::Utility, 555),
    ] {
        assert_eq!(role_max_output(&cfg, role, None), Some(cap));
    }
    let defaults = OutputCfg::default();
    for (role, cap) in [
        (Role::Orchestrator, 8192),
        (Role::Worker, 8192),
        (Role::Reviewer, 4096),
        (Role::Utility, 1024),
    ] {
        assert_eq!(role_max_output(&defaults, role, None), Some(cap));
    }
}

#[test]
fn stripping_preserves_non_text_parts_and_final_errors_and_caveats() {
    let parts = vec![
        signed_thinking("reasoning"),
        Part::Text("é世".into()),
        Part::ToolCall {
            id: "call".into(),
            name: "echo".into(),
            args: json!({"text":"x"}),
        },
        Part::ToolResult {
            id: "previous".into(),
            content: "error: missing file".into(),
            is_error: true,
        },
        Part::Text("more".into()),
        Part::Image(teff_provider::Image {
            kind: teff_provider::ImageType::Png,
            data: Arc::from(&b"pixels"[..]),
            sha256: "hash".into(),
            width: 1,
            height: 1,
        }),
    ];
    let cfg = OutputCfg::default();
    let (kept, count) = strip_narration(&parts, true, &cfg);
    assert_eq!(count, 6);
    assert_eq!(
        kept,
        vec![
            parts[0].clone(),
            parts[2].clone(),
            parts[3].clone(),
            parts[5].clone()
        ]
    );
    assert_eq!(strip_narration(&parts, false, &cfg), (parts.clone(), 0));
    let keep = OutputCfg {
        narration: "keep".into(),
        ..cfg
    };
    assert_eq!(strip_narration(&parts, true, &keep), (parts, 0));
    let final_parts = vec![Part::Text(
        "Error: failed. Caveat: partial evidence.".repeat(500),
    )];
    assert_eq!(
        strip_narration(&final_parts, false, &keep),
        (final_parts, 0)
    );
}

#[tokio::test]
async fn narration_is_live_but_absent_from_requests_and_storage_and_prefix_stays_stable() {
    let env = Env::new();
    configure(&env, json!({}));
    let thinking = signed_thinking("private reasoning");
    let mut reply = tool_reply("narration é", &[("c1", "echo", json!({"text":"hello"}))]);
    reply.insert(0, StreamEvent::Thinking(thinking.clone()));
    let final_answer = "Full answer. Error: file missing. Caveat: evidence is partial.".repeat(100);
    let script =
        ScriptedProvider::new(vec![reply, text_reply(&final_answer), text_reply("second")]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "first").await;
    run_turn(&mut front, "second").await;
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Text { text, .. } if text == "narration é"))
    );
    let assistant = &history(&requests[1])[1];
    assert_eq!(
        assistant.parts,
        vec![
            thinking,
            Part::ToolCall {
                id: "c1".into(),
                name: "echo".into(),
                args: json!({"text":"hello"}),
            }
        ]
    );
    assert!(
        history(&requests[2])
            .iter()
            .any(|message| text_of(message) == final_answer)
    );
    for pair in requests.windows(2) {
        let previous = history(&pair[0]);
        let next = &history(&pair[1])[..previous.len()];
        assert_eq!(previous, next);
        assert_eq!(pair[0].system, pair[1].system);
        assert_eq!(pair[0].tools, pair[1].tools);
    }
    let stored = read_session(&env.db(), &session);
    assert!(!stored.iter().any(|row| {
        row.content
            .as_deref()
            .is_some_and(|text| text.contains("narration é"))
    }));
    assert!(
        stored
            .iter()
            .any(|row| row.content.as_deref() == Some(final_answer.as_str()))
    );
    let details = turn_details(&env, &session);
    assert!(
        details
            .iter()
            .any(|d| d["stripped_chars"] == 11 && d["narration_chars"] == 11)
    );
    let facts = Facts::new(Arc::new(env.db()))
        .for_turn(&session, 2)
        .unwrap();
    for row in facts {
        if let Some(detail) = row.fact.detail {
            assert_ne!(detail["cache_miss"], "system_changed");
            assert_ne!(detail["cache_miss"], "tools_changed");
        }
    }
}

#[tokio::test]
async fn keep_mode_keeps_narration_in_the_next_request() {
    let env = Env::new();
    configure(&env, json!({"narration":"keep"}));
    let script = ScriptedProvider::new(vec![
        tool_reply("kept narration", &[("c1", "echo", json!({}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(
        text_of(&history(&script.requests()[1])[1]),
        "kept narration"
    );
    assert!(
        turn_details(&env, &session)
            .iter()
            .any(|d| d["stripped_chars"] == 0)
    );
}

#[tokio::test]
async fn request_and_probe_caps_use_the_protocol_role_and_catalogue_limit() {
    for (role, cap, expected) in [
        (Role::Implementor, 0, 4096),
        (Role::Worker, 1200, 1200),
        (Role::Reviewer, 9000, 4096),
    ] {
        let env = Env::new();
        configure(
            &env,
            json!({"max_output":{"implementor":cap,"worker":cap,"reviewer":cap}}),
        );
        let script = ScriptedProvider::new(vec![text_reply("probe"), text_reply("answer")]);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let (mut front, handle) = engine_with(
            &env.root,
            script.clone(),
            Approvals::Interactive,
            move |builder| {
                builder.pipeline(Arc::new(RolePipeline {
                    role,
                    probe: true,
                    outcomes,
                }));
            },
        );
        started(&mut front).await;
        run_turn(&mut front, "go").await;
        finish(front, handle).await;
        let requests = script.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|request| request.max_output == Some(expected)),
            "{role:?}"
        );
    }
}

#[tokio::test]
async fn implementor_continues_and_returns_the_whole_chain_and_records_it() {
    for (limit, responses, expected, stop, continued) in [
        (
            3,
            vec![capped("one"), text_reply("two")],
            "onetwo",
            StopReason::EndTurn,
            1,
        ),
        (
            2,
            vec![capped("one"), capped("two"), capped("three")],
            "onetwothree",
            StopReason::MaxTokens,
            2,
        ),
    ] {
        let env = Env::new();
        configure(&env, json!({"continue_max":limit}));
        let script = ScriptedProvider::new(responses);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let captured = outcomes.clone();
        let (mut front, handle) = engine_with(
            &env.root,
            script.clone(),
            Approvals::Interactive,
            move |builder| {
                builder.pipeline(Arc::new(RolePipeline {
                    role: Role::Implementor,
                    probe: false,
                    outcomes: captured,
                }));
            },
        );
        let (session, _) = started(&mut front).await;
        let events = run_turn(&mut front, "go").await;
        finish(front, handle).await;
        let requests = script.requests();
        assert_eq!(requests.len(), continued + 1);
        for request in &requests[1..] {
            assert_eq!(text_of(history(request).last().unwrap()), CONTINUE_TEXT);
        }
        let outcome = &outcomes.lock().unwrap()[0];
        assert_eq!(outcome.text, expected);
        assert_eq!(outcome.stop, stop);
        assert_eq!(outcome.model_calls as usize, continued + 1);
        assert!(
            turn_details(&env, &session)
                .iter()
                .any(|d| d["continued"] == continued)
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Status { verb, .. } if verb == "cut"))
                .count(),
            usize::from(stop == StopReason::MaxTokens)
        );
    }
}

#[tokio::test]
async fn capped_other_roles_and_disabled_continuation_stop_and_emit_cut_once() {
    for (role, limit) in [
        (Role::Orchestrator, 3),
        (Role::Worker, 3),
        (Role::Reviewer, 3),
        (Role::Utility, 3),
        (Role::Implementor, 0),
    ] {
        let env = Env::new();
        configure(&env, json!({"continue_max":limit}));
        let text = "Error and caveat remain complete.".repeat(200);
        let script = ScriptedProvider::new(vec![capped(&text)]);
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let captured = outcomes.clone();
        let (mut front, handle) = engine_with(
            &env.root,
            script.clone(),
            Approvals::Interactive,
            move |builder| {
                builder.pipeline(Arc::new(RolePipeline {
                    role,
                    probe: false,
                    outcomes: captured,
                }));
            },
        );
        started(&mut front).await;
        let events = run_turn(&mut front, "go").await;
        finish(front, handle).await;
        assert_eq!(script.requests().len(), 1);
        assert_eq!(outcomes.lock().unwrap()[0].text, text);
        assert_eq!(outcomes.lock().unwrap()[0].stop, StopReason::MaxTokens);
        assert_eq!(
            events
                .iter()
                .filter(
                    |event| matches!(event, Event::Status { verb, target, reason, .. }
            if verb == "cut" && target == "reply reached the output cap" && reason.is_none())
                )
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn a_tool_result_starts_a_fresh_continuation_chain() {
    let env = Env::new();
    configure(&env, json!({"continue_max":1}));
    let script = ScriptedProvider::new(vec![
        capped("before tool"),
        tool_reply("checking", &[("c1", "echo", json!({}))]),
        capped("after"),
        text_reply(" tool"),
    ]);
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let captured = outcomes.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |builder| {
            builder.pipeline(Arc::new(RolePipeline {
                role: Role::Implementor,
                probe: false,
                outcomes: captured,
            }));
        },
    );
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 4);
    let outcome = &outcomes.lock().unwrap()[0];
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.text, "after tool");
    assert!(
        turn_details(&env, &session)
            .iter()
            .any(|d| d["continued"] == 2)
    );
}

#[tokio::test]
async fn cancellation_during_a_chain_prevents_another_call() {
    let env = Env::new();
    configure(&env, json!({}));
    let script = ScriptedProvider::steps(vec![
        Step::Respond(capped("first")),
        Step::Hang(vec![StreamEvent::TextDelta("second".into())]),
        Step::Respond(text_reply("must not run")),
    ]);
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let captured = outcomes.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |builder| {
            builder.pipeline(Arc::new(RolePipeline {
                role: Role::Implementor,
                probe: false,
                outcomes: captured,
            }));
        },
    );
    started(&mut front).await;
    prompt(&mut front, "go").await;
    until(
        &mut front,
        |event| matches!(event, Event::Text { text, .. } if text == "second"),
    )
    .await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |event| matches!(event, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert_eq!(script.requests().len(), 2);
    assert_eq!(script.remaining(), 1);
    assert!(outcomes.lock().unwrap()[0].cancelled);
}

#[tokio::test]
async fn narration_budget_triggers_only_above_the_limit_even_with_a_low_ratio() {
    for (chars, budget, reminder) in [
        (700, 600, true),
        (500, 600, false),
        (600, 600, false),
        (700, 0, false),
    ] {
        let env = Env::new();
        configure(&env, json!({"narration_chars":budget}));
        let narration = "n".repeat(chars);
        let answer = "f".repeat(4000);
        let script = ScriptedProvider::new(vec![
            tool_reply(&narration, &[("c1", "echo", json!({}))]),
            text_reply(&answer),
            text_reply("next"),
        ]);
        let (mut front, handle) = engine_pair(&env.root, script.clone());
        started(&mut front).await;
        run_turn(&mut front, "one").await;
        run_turn(&mut front, "two").await;
        finish(front, handle).await;
        let requests = script.requests();
        assert!(!text_of(requests[0].messages.last().unwrap()).contains("Reminder"));
        assert_eq!(
            text_of(requests[2].messages.last().unwrap()).contains("Reminder"),
            reminder,
            "chars={chars}, budget={budget}"
        );
    }
}

#[test]
fn utility_effort_defaults_low_and_follows_settings_without_a_live_provider() {
    let env = config_common::Env::new();
    let (mut settings, _) = env.load();
    let cache = tempfile::tempdir().unwrap();
    let models = RoleModels::new(Arc::new(settings.clone()), cache.path()).unwrap();
    assert_eq!(
        models.effort(Role::Utility),
        Some(teff_provider::Effort::Low)
    );
    for (text, expected) in [
        ("high", Some(teff_provider::Effort::High)),
        ("medium", Some(teff_provider::Effort::Medium)),
        ("invalid", None),
    ] {
        settings.workflow.effort.utility = text.into();
        models.reload(Arc::new(settings.clone()));
        assert_eq!(models.effort(Role::Utility), expected);
    }
}
