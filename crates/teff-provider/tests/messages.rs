//! Anthropic Messages adapter against the local replay server.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::error::parse_rfc3339;
use teff_provider::http::RetryPolicy;
use teff_provider::wire::connect;
use teff_provider::{
    CacheBoundary, ChatRequest, Effort, Message, Part, Provider, ProviderEntry, ProviderError,
    ProviderSettings, Registry, Role, Secret, StopReason, StreamEvent, ToolChoice, ToolSpec, Usage,
    WireFormat, collect,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};

fn messages_fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/messages")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn sse_reply(fixture_name: &str) -> Reply {
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: messages_fixture(fixture_name).into_bytes(),
        drop_after: None,
    }
}

fn entry(id: &str, server: &Server) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings {
            base_url: Some(server.base.clone()),
            format: Some(WireFormat::Messages),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

fn adapter(
    id: &str,
    server: &Server,
    key: Option<&str>,
) -> teff_provider::wire::messages::Messages {
    teff_provider::wire::messages::Messages::new(entry(id, server), key.map(Secret::new))
        .unwrap()
        .with_retry(FAST)
}

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![Message::user("Hello")],
        ..Default::default()
    }
}

async fn stream_events(
    provider: &teff_provider::wire::messages::Messages,
    req: &ChatRequest,
) -> Vec<Result<StreamEvent, ProviderError>> {
    provider.stream(req).await.unwrap().collect().await
}

#[tokio::test]
async fn text() {
    let server = Server::start(vec![sse_reply("text.sse")]).await;
    let p = adapter("anthropic", &server, Some("sk-ant-test-key"));
    let req = request("claude-3-7-sonnet-20250219");

    let evs: Vec<_> = stream_events(&p, &req)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    assert_eq!(
        evs,
        [
            StreamEvent::TextDelta("Hello".into()),
            StreamEvent::TextDelta(", world!".into()),
            StreamEvent::Usage(Usage {
                input: 25,
                output: 15,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                cost_usd: None,
                response_id: Some("msg_01".into()),
                cache_write_known: true,
            }),
            StreamEvent::Done {
                stop: StopReason::EndTurn,
                model_served: Some("claude-3-7-sonnet-20250219".into())
            },
        ]
    );

    let sent = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/v1/messages");
    assert_eq!(sent.header("x-api-key"), Some("sk-ant-test-key"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert!(sent.header("user-agent").unwrap().starts_with("teff/"));

    let body = sent.json();
    assert_eq!(body["model"], "claude-3-7-sonnet-20250219");
    assert_eq!(body["stream"], true);
    assert_eq!(
        body["messages"][0]["content"][0],
        json!({"type": "text", "text": "Hello"})
    );
}

#[tokio::test]
async fn tool_use_with_fragments() {
    let server = Server::start(vec![sse_reply("tool_use.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let mut req = request("claude-3-7-sonnet-20250219");
    req.tools = vec![ToolSpec {
        name: "get_weather".into(),
        description: "Get weather for location".into(),
        schema: json!({
            "type": "object",
            "properties": {"location": {"type": "string"}},
            "required": ["location"]
        }),
    }];

    let stream = p.stream(&req).await.unwrap();
    let turn = collect(stream).await.unwrap();

    assert_eq!(turn.stop, StopReason::ToolUse);
    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 50,
            output: 30,
            cache_read: 0,
            cache_write: 0,
            reasoning: 0,
            cost_usd: None,
            response_id: Some("msg_02".into()),
            cache_write_known: true,
        })
    );
    assert_eq!(
        turn.message.parts,
        vec![Part::ToolCall {
            id: "toolu_01A09q90qw90lq9178350182".into(),
            name: "get_weather".into(),
            args: json!({"location": "San Francisco"}),
        }]
    );
}

#[tokio::test]
async fn thinking_with_signature_and_followup_roundtrip() {
    let server = Server::start(vec![sse_reply("thinking.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![Message::user("What is 2 + 2?")],
        effort: Some(Effort::Medium),
        tools: vec![ToolSpec {
            name: "calculator".into(),
            description: "Math calculator".into(),
            schema: json!({"type": "object"}),
        }],
        ..Default::default()
    };

    let stream = p.stream(&req).await.unwrap();
    let turn = collect(stream).await.unwrap();

    assert_eq!(turn.stop, StopReason::ToolUse);

    // Verify thinking part with signature is present in turn.message
    let thinking_part = turn
        .message
        .parts
        .iter()
        .find(|p| matches!(p, Part::Thinking { .. }))
        .expect("thinking part should be collected");

    if let Part::Thinking { text, opaque } = thinking_part {
        assert_eq!(text.as_deref(), Some("Thinking about calculating 2 + 2..."));
        let op = opaque.as_ref().expect("opaque should be populated");
        assert_eq!(op.format, WireFormat::Messages);
        assert!(
            op.raw.contains(r#""signature":"sig_abc123xyz""#),
            "opaque raw JSON must contain the exact signature: {}",
            op.raw
        );
        assert!(
            op.raw
                .contains(r#""thinking":"Thinking about calculating 2 + 2...""#),
            "opaque raw JSON must contain the exact thinking text: {}",
            op.raw
        );
    }

    // Next request echoing the assistant turn unchanged, before tool results
    let followup_req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![
            Message::user("What is 2 + 2?"),
            turn.message.clone(),
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult {
                    id: "toolu_calc".into(),
                    content: "4".into(),
                    is_error: false,
                }],
            },
        ],
        tools: req.tools.clone(),
        ..Default::default()
    };

    let body_str = p.body(&followup_req).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

    // Verify assistant message structure in the follow-up request
    let assistant_msg = &body["messages"][1];
    assert_eq!(assistant_msg["role"], "assistant");

    let blocks = assistant_msg["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2, "thinking block first, then tool use");

    // Block 0: thinking block with EXACT signature
    assert_eq!(blocks[0]["type"], "thinking");
    assert_eq!(blocks[0]["thinking"], "Thinking about calculating 2 + 2...");
    assert_eq!(
        blocks[0]["signature"], "sig_abc123xyz",
        "E2E check 2: signature MUST be present and byte-identical"
    );

    // Block 1: tool use block
    assert_eq!(blocks[1]["type"], "tool_use");
    assert_eq!(blocks[1]["id"], "toolu_calc");
    assert_eq!(blocks[1]["name"], "calculator");

    // Verify user message containing tool_result
    let user_tool_result_msg = &body["messages"][2];
    assert_eq!(user_tool_result_msg["role"], "user");
    assert_eq!(user_tool_result_msg["content"][0]["type"], "tool_result");
    assert_eq!(
        user_tool_result_msg["content"][0]["tool_use_id"],
        "toolu_calc"
    );
    assert_eq!(user_tool_result_msg["content"][0]["content"], "4");
    assert_eq!(user_tool_result_msg["content"][0]["is_error"], false);
}

#[tokio::test]
async fn redacted_thinking() {
    let server = Server::start(vec![sse_reply("redacted_thinking.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let req = request("claude-3-7-sonnet-20250219");
    let stream = p.stream(&req).await.unwrap();
    let turn = collect(stream).await.unwrap();

    assert_eq!(turn.stop, StopReason::EndTurn);

    let thinking_part = turn
        .message
        .parts
        .iter()
        .find(|p| matches!(p, Part::Thinking { .. }))
        .expect("redacted thinking part present");

    if let Part::Thinking { text, opaque } = thinking_part {
        assert!(text.is_none(), "redacted thinking has no plain text");
        let op = opaque.as_ref().unwrap();
        assert_eq!(op.format, WireFormat::Messages);
        assert!(op.raw.contains("opaque_encrypted_thought_blob"));
        assert!(op.raw.contains("redacted_thinking"));
    }

    // Follow-up request echoes redacted thinking block
    let followup = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![
            Message::user("Hello"),
            turn.message,
            Message::user("Next question"),
        ],
        ..Default::default()
    };

    let body_str = p.body(&followup).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

    let assistant_msg = &body["messages"][1];
    assert_eq!(assistant_msg["role"], "assistant");
    assert_eq!(assistant_msg["content"][0]["type"], "redacted_thinking");
    assert_eq!(
        assistant_msg["content"][0]["data"],
        "opaque_encrypted_thought_blob"
    );
}

#[tokio::test]
async fn cache_breakpoints_placement_and_fifth_dropped() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);

    // Provide 5 boundaries: AfterTools, AfterSystem, AfterMessage(0), AfterMessage(1), AfterMessage(2).
    // Spec: "At most 4; if more are given, keep the last 4 and log once per request kind.
    // A test asserts the exact JSON."
    let req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        system: vec![Part::Text("You are an expert.".into())],
        tools: vec![ToolSpec {
            name: "lookup".into(),
            description: "Lookup data".into(),
            schema: json!({"type": "object"}),
        }],
        messages: vec![
            Message::user("First user message"),
            Message {
                role: Role::Assistant,
                parts: vec![Part::Text("First assistant answer".into())],
            },
            Message::user("Second user message"),
        ],
        cache: vec![
            CacheBoundary::AfterTools,      // 1st: should be DROPPED
            CacheBoundary::AfterSystem,     // 2nd: kept
            CacheBoundary::AfterMessage(0), // 3rd: kept
            CacheBoundary::AfterMessage(1), // 4th: kept
            CacheBoundary::AfterMessage(2), // 5th: kept
        ],
        ..Default::default()
    };

    let body_str = p.body(&req).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

    // 1. Tool breakpoint was dropped: tools[0] has NO cache_control
    assert!(
        body["tools"][0].get("cache_control").is_none(),
        "Earliest boundary AfterTools must be dropped when 5 boundaries are provided"
    );

    // 2. System breakpoint was kept: system[0] has cache_control ephemeral
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );

    // 3. AfterMessage(0) kept: messages[0] has cache_control ephemeral
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );

    // 4. AfterMessage(1) kept: messages[1] has cache_control ephemeral
    assert_eq!(
        body["messages"][1]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );

    // 5. AfterMessage(2) kept: messages[2] has cache_control ephemeral
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );

    // Total breakpoints in the request must be exactly 4
    let mut total_breakpoints = 0;
    if body["system"][0].get("cache_control").is_some() {
        total_breakpoints += 1;
    }
    for tool in body["tools"].as_array().unwrap() {
        if tool.get("cache_control").is_some() {
            total_breakpoints += 1;
        }
    }
    for msg in body["messages"].as_array().unwrap() {
        for block in msg["content"].as_array().unwrap() {
            if block.get("cache_control").is_some() {
                total_breakpoints += 1;
            }
        }
    }
    assert_eq!(total_breakpoints, 4);

    // Assert exact literal JSON of cache_control
    assert_eq!(
        body["system"][0]["cache_control"].to_string(),
        r#"{"type":"ephemeral"}"#
    );
}

#[tokio::test]
async fn cache_breakpoints_on_tools_and_system() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);

    let req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        system: vec![
            Part::Text("System block 1.".into()),
            Part::Text("System block 2.".into()),
        ],
        tools: vec![
            ToolSpec {
                name: "t1".into(),
                description: "d1".into(),
                schema: json!({}),
            },
            ToolSpec {
                name: "t2".into(),
                description: "d2".into(),
                schema: json!({}),
            },
        ],
        messages: vec![Message::user("Hello")],
        cache: vec![CacheBoundary::AfterTools, CacheBoundary::AfterSystem],
        ..Default::default()
    };

    let body_str = p.body(&req).unwrap();
    let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();

    // AfterTools lands on last tool definition
    assert!(body["tools"][0].get("cache_control").is_none());
    assert_eq!(
        body["tools"][1]["cache_control"],
        json!({"type": "ephemeral"})
    );

    // AfterSystem lands on last system block
    assert!(body["system"][0].get("cache_control").is_none());
    assert_eq!(
        body["system"][1]["cache_control"],
        json!({"type": "ephemeral"})
    );
}

#[tokio::test]
async fn usage_with_cache_read_and_write() {
    let server = Server::start(vec![sse_reply("usage.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let req = request("claude-3-7-sonnet-20250219");
    let stream = p.stream(&req).await.unwrap();
    let turn = collect(stream).await.unwrap();

    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 500,
            output: 100,
            cache_read: 300,
            cache_write: 200,
            reasoning: 0,
            cost_usd: None,
            response_id: Some("msg_05".into()),
            cache_write_known: true,
        })
    );
}

#[tokio::test]
async fn rate_limit_429_with_rfc3339_and_retry_after() {
    // 1. 429 with anthropic-ratelimit-tokens-reset in RFC 3339 format
    let server1 = Server::start(vec![
        Reply::status(429, r#"{"type":"error","error":{"type":"rate_limit_error","message":"Rate limit exceeded"}}"#)
            .header("anthropic-ratelimit-tokens-reset", "2026-10-22T10:05:00Z"),
    ])
    .await;
    let p1 = adapter("anthropic", &server1, Some("k"));
    let Err(err1) = p1.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected rate limit error");
    };

    let expected_ts = UNIX_EPOCH + Duration::from_secs(1792663500); // 2026-10-22T10:05:00Z
    assert_eq!(
        err1,
        ProviderError::RateLimited {
            reset: Some(expected_ts)
        }
    );

    // 2. 429 with retry-after header
    let now = SystemTime::now();
    let server2 = Server::start(vec![
        Reply::status(429, r#"{"type":"error","error":{"type":"rate_limit_error","message":"Rate limit exceeded"}}"#)
            .header("retry-after", "20"),
    ])
    .await;
    let p2 = adapter("anthropic", &server2, Some("k"));
    let Err(err2) = p2.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected rate limit error with retry-after");
    };

    match err2 {
        ProviderError::RateLimited { reset: Some(at) } => {
            let diff = at.duration_since(now).unwrap().as_secs();
            assert!((19..=22).contains(&diff), "retry-after delay ~20s: {diff}");
        }
        other => panic!("expected RateLimited with reset, got {other:?}"),
    }
}

#[tokio::test]
async fn overloaded_529() {
    let server = Server::start(vec![Reply::status(
        529,
        r#"{"type":"error","error":{"type":"overloaded_error","message":"Anthropic is overloaded"}}"#,
    )])
    .await;
    let p = adapter("anthropic", &server, Some("k"));

    let Err(err) = p.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected 529 error");
    };
    assert_eq!(err, ProviderError::Server { status: 529 });
}

#[tokio::test]
async fn midstream_error() {
    let server = Server::start(vec![sse_reply("midstream_error.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let mut stream = p.stream(&request("claude-sonnet-4-5")).await.unwrap();

    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first, StreamEvent::TextDelta("Starting...".into()));

    let err = stream.next().await.unwrap().unwrap_err();
    assert_eq!(err, ProviderError::Server { status: 529 });

    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn auth_error_401() {
    let server = Server::start(vec![Reply::status(
        401,
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
    )])
    .await;
    let p = adapter("anthropic", &server, Some("bad-key"));

    let Err(err) = p.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected 401 auth error");
    };
    assert_eq!(err, ProviderError::Auth);
}

#[tokio::test]
async fn context_too_long() {
    // 413
    let server1 = Server::start(vec![Reply::status(413, "Payload Too Large")]).await;
    let p1 = adapter("anthropic", &server1, Some("k"));
    let Err(err1) = p1.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected 413 error");
    };
    assert_eq!(err1, ProviderError::ContextTooLong);

    // 400 prompt is too long
    let server2 = Server::start(vec![Reply::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#,
    )])
    .await;
    let p2 = adapter("anthropic", &server2, Some("k"));
    let Err(err2) = p2.stream(&request("claude-3-7-sonnet-20250219")).await else {
        panic!("expected 400 context error");
    };
    assert_eq!(err2, ProviderError::ContextTooLong);
}

#[tokio::test]
async fn ping_events_ignored() {
    let server = Server::start(vec![sse_reply("ping.sse")]).await;
    let p = adapter("anthropic", &server, Some("k"));

    let evs: Vec<_> = stream_events(&p, &request("claude-3-7-sonnet-20250219"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    assert_eq!(
        evs,
        [
            StreamEvent::TextDelta("Ping test".into()),
            StreamEvent::Usage(Usage {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                cost_usd: None,
                response_id: Some("msg_07".into()),
                cache_write_known: true,
            }),
            StreamEvent::Done {
                stop: StopReason::EndTurn,
                model_served: Some("claude-3-7-sonnet-20250219".into())
            },
        ]
    );
}

#[tokio::test]
async fn tool_choice_and_parallel_tools() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);

    let tools = vec![ToolSpec {
        name: "test_tool".into(),
        description: "desc".into(),
        schema: json!({}),
    }];

    // 1. ToolChoice::Auto with parallel_tools: false
    let req1 = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![Message::user("hi")],
        tools: tools.clone(),
        tool_choice: ToolChoice::Auto,
        parallel_tools: Some(false),
        ..Default::default()
    };
    let body1: serde_json::Value = serde_json::from_str(&p.body(&req1).unwrap()).unwrap();
    assert_eq!(
        body1["tool_choice"],
        json!({"type": "auto", "disable_parallel_tool_use": true})
    );

    // 2. ToolChoice::Required (maps to "any")
    let req2 = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![Message::user("hi")],
        tools: tools.clone(),
        tool_choice: ToolChoice::Required,
        parallel_tools: Some(true),
        ..Default::default()
    };
    let body2: serde_json::Value = serde_json::from_str(&p.body(&req2).unwrap()).unwrap();
    assert_eq!(body2["tool_choice"], json!({"type": "any"}));

    // 3. ToolChoice::Tool("test_tool")
    let req3 = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![Message::user("hi")],
        tools: tools.clone(),
        tool_choice: ToolChoice::Tool("test_tool".into()),
        ..Default::default()
    };
    let body3: serde_json::Value = serde_json::from_str(&p.body(&req3).unwrap()).unwrap();
    assert_eq!(
        body3["tool_choice"],
        json!({"type": "tool", "name": "test_tool"})
    );

    // 4. ToolChoice::None
    let req4 = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        messages: vec![Message::user("hi")],
        tools,
        tool_choice: ToolChoice::None,
        ..Default::default()
    };
    let body4: serde_json::Value = serde_json::from_str(&p.body(&req4).unwrap()).unwrap();
    assert_eq!(body4["tool_choice"], json!({"type": "none"}));
}

fn body_of(p: &teff_provider::wire::messages::Messages, req: &ChatRequest) -> serde_json::Value {
    serde_json::from_str(&p.body(req).unwrap()).unwrap()
}

fn effort_request(model: &str, effort: Effort, max_output: Option<u32>) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![Message::user("hi")],
        effort: Some(effort),
        max_output,
        ..Default::default()
    }
}

#[tokio::test]
async fn budget_models_get_a_clamped_thinking_budget_inside_max_output() {
    // Claude 4.5 and earlier take `budget_tokens`; `max_output` is the total cap.
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);

    for (effort, budget) in [
        (Effort::Low, 2048),
        (Effort::Medium, 8192),
        (Effort::High, 24576),
    ] {
        let body = body_of(
            &p,
            &effort_request("claude-sonnet-4-5", effort, Some(30000)),
        );
        assert_eq!(
            body["thinking"],
            json!({"type": "enabled", "budget_tokens": budget})
        );
        assert_eq!(body["max_tokens"], 30000, "max_output is the total");
        assert!(body.get("output_config").is_none());
    }

    // Nothing set: the catalogue's maximum, and a budget below it.
    let body = body_of(&p, &effort_request("claude-sonnet-4-5", Effort::High, None));
    assert_eq!(body["max_tokens"], 64000);
    assert_eq!(body["thinking"]["budget_tokens"], 24576);

    // Never above the catalogue's maximum for the model.
    let body = body_of(
        &p,
        &effort_request("claude-sonnet-4-5", Effort::High, Some(500_000)),
    );
    assert_eq!(body["max_tokens"], 64000);

    // The budget is clamped below max_tokens, leaving room for the answer.
    let body = body_of(
        &p,
        &effort_request("claude-sonnet-4-5", Effort::High, Some(8000)),
    );
    assert_eq!(body["max_tokens"], 8000);
    let budget = body["thinking"]["budget_tokens"].as_u64().unwrap();
    assert!((1024..8000).contains(&budget), "{budget}");

    // Too small to think in: no thinking block rather than a 400.
    let body = body_of(
        &p,
        &effort_request("claude-sonnet-4-5", Effort::High, Some(1500)),
    );
    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], 1500);

    // A model with reasoning = false gets no thinking block.
    let body = body_of(
        &p,
        &effort_request("unknown-model", Effort::High, Some(2000)),
    );
    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], 2000);
}

#[tokio::test]
async fn models_that_reject_budget_tokens_get_adaptive_thinking_with_effort() {
    // Claude 4.7 and later return a 400 for `thinking.type = enabled`; they take
    // `thinking: {type: adaptive}` and `output_config.effort`.
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);

    for model in [
        "claude-opus-4-7",
        "claude-opus-4-8",
        "claude-sonnet-4-6",
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-1",
    ] {
        for effort in [Effort::Low, Effort::Medium, Effort::High] {
            let body = body_of(&p, &effort_request(model, effort, Some(20000)));
            assert_eq!(
                body["thinking"],
                json!({"type": "adaptive", "display": "summarized"}),
                "{model}"
            );
            assert_eq!(
                body["output_config"],
                json!({"effort": effort.as_str()}),
                "{model}"
            );
            assert!(!body.to_string().contains("budget_tokens"), "{model}");
            assert_eq!(body["max_tokens"], 20000, "{model}");
        }
    }

    // Without an effort nothing is sent: these models decide for themselves.
    let mut req = effort_request("claude-opus-5-5", Effort::High, None);
    req.effort = None;
    let body = body_of(&p, &req);
    assert!(body.get("thinking").is_none() && body.get("output_config").is_none());
    assert_eq!(
        body["max_tokens"], 128000,
        "the catalogue's maximum, not more"
    );

    // The cap holds for a large `max_output` too.
    let body = body_of(
        &p,
        &effort_request("claude-opus-5-5", Effort::High, Some(900_000)),
    );
    assert_eq!(body["max_tokens"], 128000);
}

#[tokio::test]
async fn thinking_blocks_of_every_assistant_turn_go_back_unchanged() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);
    let thinking = |n: u32| Part::Thinking {
        text: Some(format!("thought {n}")),
        opaque: Some(teff_provider::Opaque {
            format: WireFormat::Messages,
            raw: format!(r#"{{"type":"thinking","thinking":"thought {n}","signature":"sig{n}"}}"#),
        }),
    };
    let assistant = |n: u32| Message {
        role: Role::Assistant,
        parts: vec![
            thinking(n),
            Part::ToolCall {
                id: format!("t{n}"),
                name: "calculator".into(),
                args: json!({"n": n}),
            },
        ],
    };
    let result = |n: u32| Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            id: format!("t{n}"),
            content: "ok".into(),
            is_error: false,
        }],
    };
    let req = ChatRequest {
        model: "claude-opus-5-5".into(),
        messages: vec![
            Message::user("go"),
            assistant(1),
            result(1),
            assistant(2),
            result(2),
        ],
        ..Default::default()
    };
    let body = body_of(&p, &req);
    let messages = body["messages"].as_array().unwrap();
    for (at, n) in [(1, 1), (3, 2)] {
        let blocks = messages[at]["content"].as_array().unwrap();
        assert_eq!(
            blocks[0],
            json!({"type": "thinking", "thinking": format!("thought {n}"), "signature": format!("sig{n}")}),
            "assistant turn {n}"
        );
        assert_eq!(blocks[1]["type"], "tool_use");
    }

    // The earlier turn's blocks do not change when a later turn is added: same prefix.
    let shorter = ChatRequest {
        messages: req.messages[..3].to_vec(),
        ..req.clone()
    };
    let short_body = body_of(&p, &shorter);
    assert_eq!(short_body["messages"][1], body["messages"][1]);
}

#[tokio::test]
async fn forced_tool_choice_falls_back_to_auto_where_thinking_is_on() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);
    let tools = vec![ToolSpec {
        name: "test_tool".into(),
        description: "desc".into(),
        schema: json!({}),
    }];
    let forced = |model: &str, effort: Option<Effort>, choice: ToolChoice| ChatRequest {
        model: model.into(),
        messages: vec![Message::user("hi")],
        tools: tools.clone(),
        tool_choice: choice,
        effort,
        ..Default::default()
    };

    // Thinking by default (Claude 5): always auto.
    let body = body_of(&p, &forced("claude-opus-5-5", None, ToolChoice::Required));
    assert_eq!(body["tool_choice"], json!({"type": "auto"}));
    let body = body_of(
        &p,
        &forced(
            "claude-sonnet-5-5",
            None,
            ToolChoice::Tool("test_tool".into()),
        ),
    );
    assert_eq!(body["tool_choice"], json!({"type": "auto"}));

    // Thinking switched on by the request.
    let body = body_of(
        &p,
        &forced(
            "claude-sonnet-4-5",
            Some(Effort::Medium),
            ToolChoice::Required,
        ),
    );
    assert_eq!(body["tool_choice"], json!({"type": "auto"}));

    // Thinking off: forcing works, as before.
    let body = body_of(&p, &forced("claude-sonnet-4-5", None, ToolChoice::Required));
    assert_eq!(body["tool_choice"], json!({"type": "any"}));
    let body = body_of(
        &p,
        &forced(
            "claude-opus-4-7",
            None,
            ToolChoice::Tool("test_tool".into()),
        ),
    );
    assert_eq!(
        body["tool_choice"],
        json!({"type": "tool", "name": "test_tool"})
    );

    // Auto and none are never changed.
    let body = body_of(&p, &forced("claude-opus-5-5", None, ToolChoice::None));
    assert_eq!(body["tool_choice"], json!({"type": "none"}));

    // The downgrade is noted once per model.
    assert_eq!(
        p.notices()
            .iter()
            .filter(|n| n.contains("forced tool choice"))
            .count(),
        3,
        "{:?}",
        p.notices()
    );
}

#[tokio::test]
async fn dropped_cache_boundaries_are_noted_once_per_model() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, None);
    let req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        system: vec![Part::Text("sys".into())],
        tools: vec![ToolSpec {
            name: "t".into(),
            description: "d".into(),
            schema: json!({}),
        }],
        messages: vec![Message::user("a"), Message::user("b"), Message::user("c")],
        cache: vec![
            CacheBoundary::AfterTools,
            CacheBoundary::AfterSystem,
            CacheBoundary::AfterMessage(0),
            CacheBoundary::AfterMessage(1),
            CacheBoundary::AfterMessage(2),
        ],
        ..Default::default()
    };
    assert!(p.notices().is_empty());
    p.body(&req).unwrap();
    p.body(&req).unwrap();
    let notices = p.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("dropped the earliest 1"), "{notices:?}");

    // Within the limit: nothing to note for another model.
    let ok = ChatRequest {
        model: "claude-sonnet-4-5".into(),
        cache: vec![CacheBoundary::AfterSystem],
        ..req.clone()
    };
    p.body(&ok).unwrap();
    assert_eq!(p.notices().len(), 1);
}

#[tokio::test]
async fn a_finished_stream_ends_without_an_error() {
    // Real streams end `message_stop` with a blank line; draining one must not produce an
    // error after `Done`.
    for name in [
        "text.sse",
        "tool_use.sse",
        "thinking.sse",
        "usage.sse",
        "ping.sse",
    ] {
        assert!(messages_fixture(name).ends_with("\n\n"), "{name}");
        let server = Server::start(vec![sse_reply(name)]).await;
        let p = adapter("anthropic", &server, Some("k"));
        let evs = stream_events(&p, &request("claude-3-7-sonnet-20250219")).await;
        assert!(evs.iter().all(Result::is_ok), "{name}: {evs:?}");
        let dones = evs
            .iter()
            .filter(|e| matches!(e, Ok(StreamEvent::Done { .. })))
            .count();
        assert_eq!(dones, 1, "{name}");
        assert!(
            matches!(evs.last(), Some(Ok(StreamEvent::Done { .. }))),
            "{name}"
        );
    }
}

#[tokio::test]
async fn request_debug_never_shows_the_key() {
    let server = Server::start(vec![]).await;
    let p = adapter("anthropic", &server, Some("sk-ant-super-secret-12345"));
    let req = request("claude-3-7-sonnet-20250219");
    let body = p.body(&req).unwrap();
    let http_req = p.build_request(&req, &body).unwrap();

    let debug_str = format!("{http_req:?} {p:?}");
    assert!(
        !debug_str.contains("sk-ant-super-secret-12345"),
        "key must never appear in Debug formatting: {debug_str}"
    );
}

#[tokio::test]
async fn opencode_session_header() {
    let req = ChatRequest {
        model: "claude-3-7-sonnet-20250219".into(),
        session: Some("opencode-session-42".into()),
        messages: vec![Message::user("hello")],
        ..Default::default()
    };

    let go = teff_provider::wire::messages::Messages::with_client(
        ProviderEntry {
            id: "opencode-go".into(),
            name: "OpenCode Go".into(),
            base_url: "https://opencode.ai/inference/go/messages/v1".into(),
            key_env: vec![],
            format: WireFormat::Messages,
            local: false,
            headers: Default::default(),
            models: vec![],
        },
        None,
        reqwest::Client::new(),
    );

    let http_req = go.build_request(&req, "{}").unwrap();
    assert_eq!(
        http_req
            .headers()
            .get("x-opencode-session")
            .unwrap()
            .to_str()
            .unwrap(),
        "opencode-session-42"
    );
}

#[tokio::test]
async fn connect_builds_the_messages_adapter_from_the_model_format() {
    let entry = ProviderEntry {
        id: "anthropic".into(),
        name: "Anthropic".into(),
        base_url: "https://api.anthropic.com/v1".into(),
        key_env: vec!["ANTHROPIC_API_KEY".into()],
        format: WireFormat::ChatCompletions,
        local: false,
        headers: Default::default(),
        models: vec![],
    };
    let mut model = entry.model_or_default("claude-3-7-sonnet");
    model.format = WireFormat::Messages;
    let p = connect(&entry, &model, Some(Secret::new("test"))).unwrap();
    assert_eq!(p.id(), "anthropic");
}

#[test]
fn rfc3339_parsing() {
    let t = parse_rfc3339("2026-10-22T10:05:00Z").unwrap();
    assert_eq!(t.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1792663500);

    let t_frac = parse_rfc3339("2026-10-22T10:05:00.500Z").unwrap();
    assert_eq!(
        t_frac.duration_since(UNIX_EPOCH).unwrap().as_millis(),
        1792663500500
    );

    let t_tz = parse_rfc3339("2026-10-22T12:05:00+02:00").unwrap();
    assert_eq!(
        t_tz.duration_since(UNIX_EPOCH).unwrap().as_secs(),
        1792663500
    );
}
