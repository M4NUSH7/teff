//! OpenAI Responses wire adapter tests against the local replay server.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::wire::responses::Responses;
use teff_provider::{
    CacheBoundary, ChatRequest, Effort, Message, Opaque, Part, Provider, ProviderEntry,
    ProviderError, ProviderSettings, Registry, Role, Secret, StopReason, StreamEvent, ToolSpec,
    Usage, WireFormat, collect,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/responses")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn sse_reply(name: &str) -> Reply {
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: fixture(name).into_bytes(),
        drop_after: None,
    }
}

fn entry(id: &str, server: &Server) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings {
            base_url: Some(server.base.clone()),
            format: Some(WireFormat::Responses),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

fn adapter(id: &str, server: &Server, key: Option<&str>) -> Responses {
    Responses::new(entry(id, server), key.map(Secret::new))
        .unwrap()
        .with_retry(FAST)
}

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![Message::user("hello")],
        ..Default::default()
    }
}

async fn events(
    provider: &Responses,
    req: &ChatRequest,
) -> Vec<Result<StreamEvent, ProviderError>> {
    provider.stream(req).await.unwrap().collect().await
}

#[tokio::test]
async fn text() {
    let server = Server::start(vec![sse_reply("text.sse")]).await;
    let p = adapter("openai", &server, Some("sk-test-key"));
    let evs: Vec<_> = events(&p, &request("gpt-5"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    assert_eq!(
        evs,
        [
            StreamEvent::TextDelta("Hello".into()),
            StreamEvent::TextDelta(", world.".into()),
            StreamEvent::Usage(Usage {
                input: 176,
                output: 4,
                cache_read: 1024,
                cache_write_known: false,
                ..Default::default()
            }),
            StreamEvent::Done {
                stop: StopReason::EndTurn,
                model_served: Some("gpt-5".into()),
            },
        ]
    );

    let sent = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/v1/responses");
    assert_eq!(sent.header("authorization"), Some("Bearer sk-test-key"));
    assert_eq!(sent.header("content-type"), Some("application/json"));
    let body = sent.json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert!(body.get("previous_response_id").is_none());
}

#[tokio::test]
async fn one_tool_call() {
    let server = Server::start(vec![sse_reply("tool_call.sse")]).await;
    let p = adapter("openai", &server, None);
    let mut req = request("gpt-5");
    req.tools = vec![ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }];
    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert_eq!(turn.stop, StopReason::ToolUse);
    assert_eq!(
        turn.message.parts,
        [Part::ToolCall {
            id: "call_abc".into(),
            name: "read_file".into(),
            args: json!({"path": "src/main.rs"}),
        }]
    );
    let body = server.requests()[0].json();
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert_eq!(body["tool_choice"], "auto");
}

#[tokio::test]
async fn parallel_tool_calls() {
    let server = Server::start(vec![sse_reply("parallel_tools.sse")]).await;
    let p = adapter("openai", &server, None);
    let evs: Vec<_> = events(&p, &request("gpt-5"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    let ends: Vec<_> = evs
        .iter()
        .filter(|e| matches!(e, StreamEvent::ToolCallEnd { .. }))
        .collect();
    assert_eq!(
        ends,
        [
            &StreamEvent::ToolCallEnd { index: 0 },
            &StreamEvent::ToolCallEnd { index: 1 },
        ]
    );

    let server = Server::start(vec![sse_reply("parallel_tools.sse")]).await;
    let p = adapter("openai", &server, None);
    let turn = collect(p.stream(&request("gpt-5")).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        turn.message.parts,
        [
            Part::ToolCall {
                id: "call_one".into(),
                name: "read_file".into(),
                args: json!({"path": "a.rs"}),
            },
            Part::ToolCall {
                id: "call_two".into(),
                name: "search".into(),
                args: json!({"query": "fn main"}),
            },
        ]
    );
}

#[tokio::test]
async fn reasoning_and_encrypted_content_round_trip() {
    let server = Server::start(vec![sse_reply("reasoning.sse"), sse_reply("text.sse")]).await;
    let p = adapter("openai", &server, Some("key"));
    let mut req = request("gpt-5");
    req.effort = Some(Effort::High);

    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert_eq!(turn.stop, StopReason::EndTurn);

    let thinking_part = &turn.message.parts[0];
    let (text, raw) = match thinking_part {
        Part::Thinking {
            text,
            opaque:
                Some(Opaque {
                    format: WireFormat::Responses,
                    raw,
                }),
        } => (text.clone(), raw.clone()),
        other => panic!("expected Thinking part with Responses opaque, got {other:?}"),
    };
    assert_eq!(text.as_deref(), Some("Thinking about the problem"));
    assert!(
        raw.contains("encrypted_content") && raw.contains("gAAAAABencrypted_payload_12345"),
        "raw: {raw}"
    );

    // Follow-up request echoes the encrypted reasoning item byte for byte in input
    let next = ChatRequest {
        messages: vec![
            Message::user("solve this"),
            turn.message.clone(),
            Message {
                role: Role::User,
                parts: vec![Part::Text("continue".into())],
            },
        ],
        ..request("gpt-5")
    };

    collect(p.stream(&next).await.unwrap()).await.unwrap();
    let sent = &server.requests()[1];
    let body_json = sent.json();
    let input = body_json["input"].as_array().expect("input array");
    let echoed_reasoning = input
        .iter()
        .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("reasoning"))
        .expect("echoed reasoning item in input");

    assert_eq!(
        echoed_reasoning["encrypted_content"],
        "gAAAAABencrypted_payload_12345"
    );
    assert_eq!(echoed_reasoning["id"], "rs_456");
}

#[tokio::test]
async fn usage_cached() {
    let server = Server::start(vec![sse_reply("usage_cached.sse")]).await;
    let p = adapter("openai", &server, None);
    let turn = collect(p.stream(&request("gpt-5")).await.unwrap())
        .await
        .unwrap();

    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 500, // 2000 - 1500 cached
            output: 10,
            cache_read: 1500,
            cache_write: 0,
            reasoning: 5,
            cost_usd: Some(0.0035),
            response_id: None,
            cache_write_known: false,
        })
    );
}

#[tokio::test]
async fn rate_limit_429() {
    let server = Server::start(vec![Reply::status(429, "{}").header("retry-after", "30")]).await;
    let p = adapter("openai", &server, Some("k"));
    let err = p.stream(&request("gpt-5")).await.err().unwrap();
    match err {
        ProviderError::RateLimited { reset: Some(_) } => {}
        other => panic!("expected RateLimited with reset, got {other:?}"),
    }
}

#[tokio::test]
async fn failed_stream() {
    let server = Server::start(vec![sse_reply("failed.sse")]).await;
    let p = adapter("openai", &server, None);
    let evs = events(&p, &request("gpt-5")).await;
    assert_eq!(evs[0], Ok(StreamEvent::TextDelta("Starting...".into())));
    assert!(matches!(evs[1], Err(ProviderError::Server { status: 503 })));
}

#[tokio::test]
async fn stateless_store_false_and_no_previous_response_id() {
    let server = Server::start(vec![sse_reply("text.sse")]).await;
    let p = adapter("openai", &server, None);
    let mut req = request("gpt-5");
    req.cache = vec![
        CacheBoundary::AfterSystem,
        CacheBoundary::AfterTools,
        CacheBoundary::AfterMessage(0),
    ];
    let body = p.body(&req).unwrap();
    assert!(body.contains("\"store\":false"), "{body}");
    assert!(!body.contains("previous_response_id"), "{body}");
    // CacheBoundary is ignored: no cache_control
    assert!(!body.contains("cache_control"), "{body}");
}

#[tokio::test]
async fn list_models() {
    let server = Server::start(vec![Reply::status(
        200,
        r#"{"object":"list","data":[{"id":"gpt-5"},{"id":"gpt-5-mini"}]}"#,
    )])
    .await;
    let p = adapter("openai", &server, Some("k"));
    assert_eq!(p.list_models().await.unwrap(), ["gpt-5", "gpt-5-mini"]);
    assert_eq!(server.requests()[0].path, "/v1/models");
}

#[tokio::test]
async fn each_reasoning_item_shows_its_own_summary_text() {
    let server = Server::start(vec![sse_reply("two_reasoning.sse")]).await;
    let p = adapter("openai", &server, None);
    let mut req = request("gpt-5");
    req.effort = Some(Effort::Medium);
    let evs: Vec<_> = events(&p, &req)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let texts: Vec<_> = evs
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Thinking(Part::Thinking { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        [
            Some("First idea.".to_string()),
            Some("Second idea.".to_string())
        ]
    );
}

#[tokio::test]
async fn in_stream_string_error_codes_map_to_their_kinds() {
    for (fixture, expected) in [
        (
            "error_rate_limit.sse",
            ProviderError::RateLimited { reset: None },
        ),
        (
            "error_quota.sse",
            ProviderError::QuotaExhausted { reset: None },
        ),
    ] {
        let server = Server::start(vec![sse_reply(fixture)]).await;
        let p = adapter("openai", &server, None);
        let evs = events(&p, &request("gpt-5")).await;
        assert_eq!(
            evs.last().unwrap().as_ref().unwrap_err(),
            &expected,
            "{fixture}"
        );
    }
}

#[tokio::test]
async fn naming_max_output_tokens_is_not_a_context_error() {
    let server = Server::start(vec![sse_reply("error_bad_param.sse")]).await;
    let p = adapter("openai", &server, None);
    let evs = events(&p, &request("gpt-5")).await;
    match evs.last().unwrap() {
        Err(ProviderError::BadRequest { message }) => {
            assert!(message.contains("max_output_tokens"), "{message}")
        }
        other => panic!("expected BadRequest, got {other:?}"),
    }
}
