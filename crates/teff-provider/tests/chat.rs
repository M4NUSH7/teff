//! Chat Completions adapter against the local replay server.

mod support;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::keys::{self, KeyStore};
use teff_provider::{
    CacheBoundary, ChatCompletions, ChatRequest, Effort, Message, Opaque, Part, Provider,
    ProviderEntry, ProviderError, ProviderSettings, Registry, Role, Secret, StopReason,
    StreamEvent, ToolSpec, Usage, WireFormat, collect,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};

/// The catalogue entry for `id`, pointed at the local server as `[providers.<id>] base_url` would.
fn entry(id: &str, server: &Server) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings {
            base_url: Some(server.base.clone()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

fn adapter(id: &str, server: &Server, key: Option<&str>) -> ChatCompletions {
    ChatCompletions::new(entry(id, server), key.map(Secret::new))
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
    provider: &ChatCompletions,
    req: &ChatRequest,
) -> Vec<Result<StreamEvent, ProviderError>> {
    provider.stream(req).await.unwrap().collect().await
}

#[tokio::test]
async fn text() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let p = adapter("deepseek", &server, Some("k"));
    let evs: Vec<_> = events(&p, &request("deepseek-flash"))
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
                response_id: Some("chatcmpl-1".into()),
                cache_write_known: false,
                ..Default::default()
            }),
            StreamEvent::Done {
                stop: StopReason::EndTurn,
                model_served: Some("gpt-x-2026".into())
            },
        ]
    );
    let sent = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.path, "/v1/chat/completions");
    assert_eq!(sent.header("authorization"), Some("Bearer k"));
    assert!(sent.header("user-agent").unwrap().starts_with("teff/"));
    let body = sent.json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(
        body["messages"][0],
        json!({"role": "user", "content": "hello"})
    );
}

#[tokio::test]
async fn one_tool_call() {
    let server = Server::start(vec![Reply::sse("tool_call.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let mut req = request("deepseek-flash");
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
            args: json!({"path": "src/main.rs"})
        }]
    );
    let body = server.requests()[0].json();
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    assert_eq!(body["tool_choice"], "auto");
}

#[tokio::test]
async fn parallel_tool_calls_with_interleaved_fragments() {
    let server = Server::start(vec![Reply::sse("parallel_tools.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let evs: Vec<_> = events(&p, &request("deepseek-flash"))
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
            &StreamEvent::ToolCallEnd { index: 1 }
        ]
    );

    let server = Server::start(vec![Reply::sse("parallel_tools.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let turn = collect(p.stream(&request("deepseek-flash")).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        turn.message.parts,
        [
            Part::ToolCall {
                id: "call_one".into(),
                name: "read_file".into(),
                args: json!({"path": "a.rs"})
            },
            Part::ToolCall {
                id: "call_two".into(),
                name: "search".into(),
                args: json!({"query": "fn main"})
            },
        ]
    );
}

#[tokio::test]
async fn reasoning_content_becomes_thinking_and_is_not_sent_back() {
    let server = Server::start(vec![Reply::sse("reasoning.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let evs: Vec<_> = events(&p, &request("deepseek-v4-pro"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(evs[0], StreamEvent::ThinkingDelta("The user wants".into()));
    assert_eq!(evs[1], StreamEvent::ThinkingDelta(" a number.".into()));
    assert_eq!(evs[2], StreamEvent::TextDelta("42".into()));
    assert_eq!(
        evs[3],
        StreamEvent::Thinking(Part::Thinking {
            text: Some("The user wants a number.".into()),
            opaque: None
        })
    );
    assert_eq!(
        evs[4],
        StreamEvent::Usage(Usage {
            input: 64,
            output: 90,
            reasoning: 88,
            response_id: Some("r-1".into()),
            cache_write_known: false,
            ..Default::default()
        })
    );

    // Plain reasoning text is display-only: the next request carries no reasoning field.
    let next = ChatRequest {
        messages: vec![
            Message::user("q"),
            Message {
                role: Role::Assistant,
                parts: vec![
                    Part::Thinking {
                        text: Some("secret".into()),
                        opaque: None,
                    },
                    Part::Text("42".into()),
                ],
            },
        ],
        ..request("deepseek-v4-pro")
    };
    let body = p.body(&next).unwrap();
    assert!(
        !body.contains("secret") && !body.contains("reasoning"),
        "{body}"
    );
}

/// The two `reasoning_details` objects exactly as the fixture streamed them.
const DETAILS: &str = r#"[{"type":"reasoning.text","text":"Let me check the file.","format":"anthropic-claude-v1","index":0},{"type":"reasoning.text","signature":"ErUBCkYIBxgCKkB3sig==","format":"anthropic-claude-v1","index":0}]"#;

#[tokio::test]
async fn reasoning_details_round_trip_byte_for_byte() {
    let server = Server::start(vec![
        Reply::sse("reasoning_details.sse"),
        Reply::sse("text.sse"),
    ])
    .await;
    let p = adapter("openrouter", &server, Some("k"));
    let model = "anthropic/claude-sonnet-4.6";
    let turn = collect(p.stream(&request(model)).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        turn.message.parts[0],
        Part::Thinking {
            text: Some("Let me check the file.".into()),
            opaque: Some(Opaque {
                format: WireFormat::ChatCompletions,
                raw: DETAILS.into()
            }),
        }
    );
    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 104,
            output: 60,
            cache_read: 4096,
            cache_write: 1000,
            reasoning: 12,
            cost_usd: Some(0.004215),
            response_id: Some("gen-1".into()),
            cache_write_known: true,
        })
    );
    assert_eq!(turn.model_served.as_deref(), Some(model));

    let next = ChatRequest {
        messages: vec![
            Message::user("hello"),
            turn.message.clone(),
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult {
                    id: "toolu_01".into(),
                    content: "# teff".into(),
                    is_error: false,
                }],
            },
        ],
        ..request(model)
    };
    collect(p.stream(&next).await.unwrap()).await.unwrap();
    let sent = &server.requests()[1];
    assert!(
        sent.body
            .contains(&format!("\"reasoning_details\":{DETAILS}")),
        "{}",
        sent.body
    );
    let body = sent.json();
    assert_eq!(body["messages"][1]["tool_calls"][0]["id"], "toolu_01");
    assert_eq!(
        body["messages"][2],
        json!({"role": "tool", "content": "# teff", "tool_call_id": "toolu_01"})
    );
}

#[tokio::test]
async fn usage_in_the_final_chunk() {
    let server = Server::start(vec![Reply::sse("usage_final_chunk.sse")]).await;
    let p = adapter("zai", &server, None);
    let turn = collect(p.stream(&request("glm-5.3")).await.unwrap())
        .await
        .unwrap();
    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 388,
            output: 3,
            cache_read: 512,
            response_id: Some("u-1".into()),
            cache_write_known: false,
            ..Default::default()
        })
    );
    assert_eq!(turn.message.parts, [Part::Text("Done.".into())]);
}

#[tokio::test]
async fn a_wire_without_a_cache_write_count_leaves_it_unknown() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let p = adapter("deepseek", &server, Some("k"));
    let turn = collect(p.stream(&request("deepseek-flash")).await.unwrap())
        .await
        .unwrap();
    let usage = turn.usage.unwrap();
    assert_eq!((usage.cache_write, usage.cache_write_known), (0, false));
}

#[tokio::test]
async fn usage_missing() {
    let server = Server::start(vec![Reply::sse("usage_missing.sse")]).await;
    let p = adapter("lmstudio", &server, None);
    let evs: Vec<_> = events(&p, &request("qwen/qwen3-30b-a3b-2507"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert!(!evs.iter().any(|e| matches!(e, StreamEvent::Usage(_))));
    assert_eq!(
        evs.last().unwrap(),
        &StreamEvent::Done {
            stop: StopReason::MaxTokens,
            model_served: Some("qwen3-30b-a3b".into())
        }
    );
    assert_eq!(server.requests()[0].header("authorization"), None);
}

enum Expect {
    In(f64),
    At(SystemTime),
}

#[tokio::test]
async fn rate_limit_reset_from_each_header_form() {
    let date = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    let cases = [
        (
            Reply::status(429, "{}").header("retry-after", "30"),
            Expect::In(30.0),
        ),
        (
            Reply::status(429, "{}").header("retry-after", &httpdate::fmt_http_date(date)),
            Expect::At(date),
        ),
        (
            Reply::status(429, "{}").header("x-ratelimit-reset-requests", "1m30s"),
            Expect::In(90.0),
        ),
        (
            Reply::status(429, "{}").header("x-ratelimit-reset-tokens", "250ms"),
            Expect::In(0.25),
        ),
        (
            Reply::status(429, "{}").header("x-ratelimit-reset", "1999999999000"),
            Expect::At(UNIX_EPOCH + Duration::from_millis(1_999_999_999_000)),
        ),
    ];
    for (reply, expect) in cases {
        let server = Server::start(vec![reply]).await;
        let p = adapter("openrouter", &server, Some("k"));
        let before = SystemTime::now();
        let Err(ProviderError::RateLimited { reset: Some(reset) }) = p.stream(&request("m")).await
        else {
            panic!("expected a rate limit with a reset time");
        };
        match expect {
            Expect::At(at) => assert_eq!(reset, at),
            Expect::In(secs) => {
                let delta = reset.duration_since(before).unwrap().as_secs_f64();
                assert!((delta - secs).abs() < 2.0, "{delta} vs {secs}");
            }
        }
        assert_eq!(server.requests().len(), 1, "429 is not retried");
    }
}

#[tokio::test]
async fn quota_exhausted_is_not_a_rate_limit() {
    let body =
        r#"{"error":{"message":"You exceeded your current quota","code":"insufficient_quota"}}"#;
    let server = Server::start(vec![Reply::status(429, body).header("retry-after", "60")]).await;
    let p = adapter("deepseek", &server, None);
    assert!(matches!(
        p.stream(&request("m")).await,
        Err(ProviderError::QuotaExhausted { reset: Some(_) })
    ));
}

struct NoKeychain;
impl KeyStore for NoKeychain {
    fn get(&self, _: &str) -> Option<String> {
        None
    }
}

#[tokio::test]
async fn auth_error_never_shows_the_key() {
    let env = |name: &str| {
        std::env::var(name)
            .ok()
            .or_else(|| Some("sk-test-123".to_string()))
    };
    let (key, _) = keys::lookup_with(
        "openrouter",
        &["OPENROUTER_API_KEY".to_string()],
        &env,
        &NoKeychain,
    )
    .unwrap();
    let echoed = format!(
        r#"{{"error":{{"message":"Invalid key {}","code":401}}}}"#,
        key.expose()
    );
    let server = Server::start(vec![
        Reply::status(401, &echoed),
        Reply::status(400, &echoed),
    ])
    .await;
    let p = ChatCompletions::new(entry("openrouter", &server), Some(key.clone()))
        .unwrap()
        .with_retry(FAST);
    let err = p.stream(&request("m")).await.err().unwrap();
    assert_eq!(err, ProviderError::Auth);
    let bad = p.stream(&request("m")).await.err().unwrap();
    let printed = format!("{err} {err:?} {bad} {bad:?} {p:?} {key} {key:?}");
    println!("formatted errors: {printed}");
    assert!(
        matches!(&bad, ProviderError::BadRequest { message } if message.contains("[redacted]"))
    );
    assert!(!printed.contains(key.expose()), "{printed}");
}

#[tokio::test]
async fn malformed_chunk_is_a_decode_error() {
    let server = Server::start(vec![Reply::sse("malformed.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let evs = events(&p, &request("m")).await;
    assert_eq!(evs[0], Ok(StreamEvent::TextDelta("Par".into())));
    assert!(matches!(evs[1], Err(ProviderError::Decode { .. })));
    assert_eq!(evs.len(), 2, "the stream stops at the first error");
}

#[tokio::test]
async fn error_inside_the_stream() {
    let server = Server::start(vec![Reply::sse("midstream_error.sse")]).await;
    let p = adapter("openrouter", &server, None);
    let evs = events(&p, &request("anthropic/claude-sonnet-4.6")).await;
    assert_eq!(evs[0], Ok(StreamEvent::TextDelta("Start".into())));
    assert_eq!(evs[1], Err(ProviderError::Server { status: 502 }));
}

#[tokio::test]
async fn connection_dropped_mid_stream_errors_without_retry() {
    let partial = support::fixture("dropped.sse").find(" off here").unwrap();
    let server = Server::start(vec![
        Reply::sse("dropped.sse").drop_after(partial),
        Reply::sse("text.sse"),
    ])
    .await;
    let p = adapter("deepseek", &server, None);
    let evs = events(&p, &request("m")).await;
    assert_eq!(
        evs[0],
        Ok(StreamEvent::TextDelta("This answer is cut".into()))
    );
    assert!(
        matches!(evs.last().unwrap(), Err(ProviderError::Network { .. })),
        "{evs:?}"
    );
    assert_eq!(
        server.requests().len(),
        1,
        "nothing retries after the first byte"
    );
}

#[tokio::test]
async fn server_errors_retry_twice_before_the_first_byte() {
    let server = Server::start(vec![
        Reply::status(503, ""),
        Reply::status(502, ""),
        Reply::sse("text.sse"),
    ])
    .await;
    let p = adapter("deepseek", &server, None);
    assert!(
        collect(p.stream(&request("m")).await.unwrap())
            .await
            .is_ok()
    );
    assert_eq!(server.requests().len(), 3);

    let server = Server::start(vec![Reply::status(500, "")]).await;
    let p = adapter("deepseek", &server, None);
    assert_eq!(
        p.stream(&request("m")).await.err(),
        Some(ProviderError::Server { status: 500 })
    );
    assert_eq!(server.requests().len(), 3);
}

fn cached_request(model: &str) -> ChatRequest {
    let mut messages = Vec::new();
    for i in 0..6 {
        messages.push(Message::user(format!("turn {i}")));
    }
    ChatRequest {
        model: model.into(),
        system: vec![Part::Text("You are teff.".into())],
        messages,
        tools: vec![ToolSpec {
            name: "t".into(),
            description: "d".into(),
            schema: json!({"type": "object"}),
        }],
        cache: vec![
            CacheBoundary::AfterTools,
            CacheBoundary::AfterSystem,
            CacheBoundary::AfterMessage(1),
            CacheBoundary::AfterMessage(3),
            CacheBoundary::AfterMessage(4),
            CacheBoundary::AfterMessage(5),
        ],
        effort: Some(Effort::High),
        parallel_tools: Some(false),
        ..Default::default()
    }
}

#[tokio::test]
async fn openrouter_anthropic_gets_at_most_four_breakpoints() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let p = adapter("openrouter", &server, None);
    collect(
        p.stream(&cached_request("anthropic/claude-sonnet-4.6"))
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    let sent = &server.requests()[0];
    assert_eq!(
        sent.body.matches("cache_control").count(),
        4,
        "{}",
        sent.body
    );
    let body = sent.json();
    let ephemeral = json!({"type": "ephemeral"});
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"], ephemeral,
        "system"
    );
    for i in [1, 3, 4] {
        assert_eq!(
            body["messages"][i + 1]["content"][0]["cache_control"],
            ephemeral,
            "message {i}"
        );
    }
    assert!(
        body["messages"][6]["content"].is_string(),
        "the fifth boundary is dropped"
    );
    assert_eq!(body["reasoning"], json!({"effort": "high"}));
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(body["parallel_tool_calls"], false);
}

#[tokio::test]
async fn plain_provider_gets_no_breakpoints() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let p = adapter("deepseek", &server, None);
    collect(p.stream(&cached_request("deepseek-v4-pro")).await.unwrap())
        .await
        .unwrap();
    let sent = &server.requests()[0];
    assert!(!sent.body.contains("cache_control"), "{}", sent.body);
    let body = sent.json();
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "You are teff."})
    );
    assert_eq!(body["reasoning_effort"], "high");
}

#[tokio::test]
async fn opencode_go_sends_the_session_header() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let p = adapter("opencode-go", &server, Some("k"));
    let req = ChatRequest {
        session: Some("conv-42".into()),
        ..request("glm-5.3")
    };
    collect(p.stream(&req).await.unwrap()).await.unwrap();
    let sent = &server.requests()[0];
    assert_eq!(sent.header("x-opencode-session"), Some("conv-42"));
    assert!(sent.header("user-agent").unwrap().starts_with("teff/"));
}

#[tokio::test]
async fn list_models() {
    let server = Server::start(vec![Reply::status(
        200,
        r#"{"object":"list","data":[{"id":"a"},{"id":"b"}]}"#,
    )])
    .await;
    let p = adapter("deepseek", &server, Some("k"));
    assert_eq!(p.list_models().await.unwrap(), ["a", "b"]);
    assert_eq!(server.requests()[0].path, "/v1/models");
}

#[tokio::test]
async fn a_tool_call_start_waits_for_the_function_name() {
    let server = Server::start(vec![Reply::sse("tool_call_late_name.sse")]).await;
    let p = adapter("deepseek", &server, None);
    let mut req = request("deepseek-flash");
    req.tools = vec![ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        schema: json!({"type": "object"}),
    }];
    let evs: Vec<_> = events(&p, &req)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        evs[0],
        StreamEvent::ToolCallStart {
            index: 0,
            id: "call_late".into(),
            name: "read_file".into()
        }
    );
    let args: String = evs
        .iter()
        .filter_map(|e| match e {
            StreamEvent::ToolCallArgs { fragment, .. } => Some(fragment.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(args, r#"{"path": "a.rs"}"#);
    let turn = teff_provider::collect(Box::pin(futures_util::stream::iter(
        evs.into_iter().map(Ok),
    )))
    .await
    .unwrap();
    assert_eq!(
        turn.message.parts,
        [Part::ToolCall {
            id: "call_late".into(),
            name: "read_file".into(),
            args: json!({"path": "a.rs"})
        }]
    );
}
