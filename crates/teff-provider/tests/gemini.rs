//! Google Gemini wire adapter tests against the local replay server.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::wire::gemini::{GEMINI_KEY_HEADER, Gemini};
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
        .join("tests/fixtures/gemini")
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
            format: Some(WireFormat::Gemini),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

fn adapter(id: &str, server: &Server, key: Option<&str>) -> Gemini {
    Gemini::new(entry(id, server), key.map(Secret::new))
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

async fn events(provider: &Gemini, req: &ChatRequest) -> Vec<Result<StreamEvent, ProviderError>> {
    provider.stream(req).await.unwrap().collect().await
}

#[tokio::test]
async fn text() {
    let server = Server::start(vec![sse_reply("text.sse")]).await;
    let p = adapter("google", &server, Some("test-api-key"));
    let evs: Vec<_> = events(&p, &request("gemini-3.8-flash"))
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    assert_eq!(
        evs,
        [
            StreamEvent::TextDelta("Hello, ".into()),
            StreamEvent::TextDelta("world!".into()),
            StreamEvent::Usage(Usage {
                input: 10,
                output: 5,
                cache_read: 0,
                cache_write: 0,
                reasoning: 0,
                cost_usd: None,
                response_id: None,
                cache_write_known: false,
            }),
            StreamEvent::Done {
                stop: StopReason::EndTurn,
                model_served: Some("gemini-3.8-flash".into()),
            },
        ]
    );

    let sent = &server.requests()[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(
        sent.path,
        "/v1/models/gemini-3.8-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(sent.header(GEMINI_KEY_HEADER), Some("test-api-key"));
    assert_eq!(sent.header("content-type"), Some("application/json"));
}

#[tokio::test]
async fn one_tool_call() {
    let server = Server::start(vec![sse_reply("tool_call.sse")]).await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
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
            id: "call_0_0".into(),
            name: "read_file".into(),
            args: json!({"path": "src/main.rs"}),
        }]
    );

    let body = server.requests()[0].json();
    let decl = &body["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["name"], "read_file");
    assert_eq!(body["toolConfig"]["functionCallingConfig"]["mode"], "AUTO");
}

#[tokio::test]
async fn parallel_tools_two_calls_same_function_map_back_correctly() {
    let server = Server::start(vec![sse_reply("parallel_tools.sse"), sse_reply("text.sse")]).await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
    req.tools = vec![ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }];

    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert_eq!(turn.stop, StopReason::ToolUse);
    assert_eq!(
        turn.message.parts,
        [
            Part::ToolCall {
                id: "call_0_0".into(),
                name: "read_file".into(),
                args: json!({"path": "file1.txt"}),
            },
            Part::ToolCall {
                id: "call_0_1".into(),
                name: "read_file".into(),
                args: json!({"path": "file2.txt"}),
            },
        ]
    );

    // Follow-up request provides tool responses for both calls to read_file
    let next = ChatRequest {
        messages: vec![
            Message::user("read both files"),
            turn.message.clone(),
            Message {
                role: Role::Tool,
                parts: vec![
                    Part::ToolResult {
                        id: "call_0_0".into(),
                        content: "CONTENT_A".into(),
                        is_error: false,
                    },
                    Part::ToolResult {
                        id: "call_0_1".into(),
                        content: "CONTENT_B".into(),
                        is_error: false,
                    },
                ],
            },
        ],
        ..request("gemini-3.8-flash")
    };

    collect(p.stream(&next).await.unwrap()).await.unwrap();
    let sent = &server.requests()[1];
    let body = sent.json();
    let contents = body["contents"].as_array().expect("contents array");
    let tool_response_turn = &contents[2];
    assert_eq!(tool_response_turn["role"], "user");
    let parts = tool_response_turn["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 2);

    assert_eq!(parts[0]["functionResponse"]["name"], "read_file");
    assert_eq!(
        parts[0]["functionResponse"]["response"]["output"],
        "CONTENT_A"
    );

    assert_eq!(parts[1]["functionResponse"]["name"], "read_file");
    assert_eq!(
        parts[1]["functionResponse"]["response"]["output"],
        "CONTENT_B"
    );
}

#[tokio::test]
async fn thought_signatures_round_trip_unchanged() {
    let server = Server::start(vec![
        sse_reply("thought_signature.sse"),
        sse_reply("text.sse"),
    ])
    .await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
    req.effort = Some(Effort::High);

    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert_eq!(turn.stop, StopReason::EndTurn);

    // Turn parts must contain thinking parts with thoughtSignature in opaque
    let thinking_parts: Vec<_> = turn
        .message
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Thinking {
                text,
                opaque:
                    Some(Opaque {
                        format: WireFormat::Gemini,
                        raw,
                    }),
            } => Some((text.clone(), raw.clone())),
            _ => None,
        })
        .collect();

    assert_eq!(thinking_parts.len(), 2);
    assert!(thinking_parts[0].1.contains("thoughtSignature"));
    assert!(thinking_parts[0].1.contains("sig_turn1_step1"));
    assert!(thinking_parts[1].1.contains("sig_turn1_step2"));

    // Next request echoes the model turn with the thought signatures intact
    let next = ChatRequest {
        messages: vec![
            Message::user("question"),
            turn.message.clone(),
            Message::user("thanks"),
        ],
        ..request("gemini-3.8-flash")
    };

    collect(p.stream(&next).await.unwrap()).await.unwrap();
    let sent = &server.requests()[1];
    let body_str = &sent.body;
    assert!(
        body_str.contains("thoughtSignature")
            && body_str.contains("sig_turn1_step1")
            && body_str.contains("sig_turn1_step2"),
        "body was: {body_str}"
    );
}

fn read_file_tool() -> ToolSpec {
    ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }
}

/// The parts of the `index`-th model turn in a request body.
fn model_parts(body: &serde_json::Value, index: usize) -> Vec<serde_json::Value> {
    body["contents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["role"] == "model")
        .nth(index)
        .unwrap_or_else(|| panic!("no model turn {index} in {body}"))["parts"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_signed_function_call_is_echoed_once() {
    let server = Server::start(vec![
        sse_reply("signed_function_call.sse"),
        sse_reply("text.sse"),
    ])
    .await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
    req.tools = vec![read_file_tool()];

    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert_eq!(turn.stop, StopReason::ToolUse);
    assert_eq!(
        turn.message
            .parts
            .iter()
            .filter(|p| matches!(p, Part::ToolCall { .. }))
            .count(),
        1
    );

    let next = ChatRequest {
        messages: vec![
            Message::user("read it"),
            turn.message.clone(),
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult {
                    id: "call_0_0".into(),
                    content: "fn main() {}".into(),
                    is_error: false,
                }],
            },
        ],
        tools: req.tools.clone(),
        ..request("gemini-3.8-flash")
    };
    collect(p.stream(&next).await.unwrap()).await.unwrap();
    let body = server.requests()[1].json();

    // One part for the one call, and it keeps its signature.
    assert_eq!(
        model_parts(&body, 0),
        [json!({
            "functionCall": {"name": "read_file", "args": {"path": "a.rs"}},
            "thoughtSignature": "SIG_CALL"
        })]
    );
    let responses = body["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["functionResponse"]["name"], "read_file");
}

#[tokio::test]
async fn call_ids_are_unique_across_turns_and_results_map_back_by_name() {
    let server = Server::start(vec![
        sse_reply("tool_call.sse"),
        sse_reply("grep_call.sse"),
        sse_reply("text.sse"),
    ])
    .await;
    let p = adapter("google", &server, None);
    let mut first = request("gemini-3.8-flash");
    first.tools = vec![read_file_tool()];

    // Turn 1: read_file.
    let turn1 = collect(p.stream(&first).await.unwrap()).await.unwrap();
    let Part::ToolCall { id: id1, .. } = &turn1.message.parts[0] else {
        panic!("{:?}", turn1.message);
    };
    assert_eq!(id1, "call_0_0");
    let result = |id: &str, text: &str| Message {
        role: Role::Tool,
        parts: vec![Part::ToolResult {
            id: id.into(),
            content: text.into(),
            is_error: false,
        }],
    };

    // Turn 2: the history has one assistant message, so the new call is call_1_0.
    let second = ChatRequest {
        messages: vec![
            Message::user("go"),
            turn1.message.clone(),
            result(id1, "FILE"),
        ],
        tools: first.tools.clone(),
        ..request("gemini-3.8-flash")
    };
    let turn2 = collect(p.stream(&second).await.unwrap()).await.unwrap();
    let Part::ToolCall { id: id2, name, .. } = &turn2.message.parts[0] else {
        panic!("{:?}", turn2.message);
    };
    assert_eq!(name, "grep");
    assert_eq!(id2, "call_1_0");
    assert_ne!(id1, id2);

    // Turn 3: both results go back under the name of the call that made them.
    let third = ChatRequest {
        messages: vec![
            Message::user("go"),
            turn1.message.clone(),
            result(id1, "FILE"),
            turn2.message.clone(),
            result(id2, "MATCHES"),
        ],
        tools: first.tools.clone(),
        ..request("gemini-3.8-flash")
    };
    collect(p.stream(&third).await.unwrap()).await.unwrap();
    let body = server.requests()[2].json();
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(
        contents[2]["parts"][0]["functionResponse"]["name"],
        "read_file"
    );
    assert_eq!(
        contents[2]["parts"][0]["functionResponse"]["response"]["output"],
        "FILE"
    );
    assert_eq!(contents[4]["parts"][0]["functionResponse"]["name"], "grep");
    assert_eq!(
        contents[4]["parts"][0]["functionResponse"]["response"]["output"],
        "MATCHES"
    );
}

#[tokio::test]
async fn a_signed_text_part_still_emits_its_text_and_is_echoed_once_in_place() {
    let server = Server::start(vec![sse_reply("signed_text.sse"), sse_reply("text.sse")]).await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
    req.effort = Some(Effort::High);

    let evs: Vec<_> = events(&p, &req)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let text: String = evs
        .iter()
        .filter_map(|e| match e {
            StreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "The answer continues.", "the answer reaches the user");
    assert!(
        evs.iter()
            .any(|e| matches!(e, StreamEvent::ThinkingDelta(t) if t == "Considering."))
    );

    let server2 = Server::start(vec![sse_reply("signed_text.sse"), sse_reply("text.sse")]).await;
    let p2 = adapter("google", &server2, None);
    let turn = collect(p2.stream(&req).await.unwrap()).await.unwrap();
    assert!(
        turn.message
            .parts
            .iter()
            .any(|p| matches!(p, Part::Text(t) if t == "The answer continues.")),
        "{:?}",
        turn.message
    );

    let next = ChatRequest {
        messages: vec![
            Message::user("question"),
            turn.message.clone(),
            Message::user("thanks"),
        ],
        ..request("gemini-3.8-flash")
    };
    collect(p2.stream(&next).await.unwrap()).await.unwrap();
    let body = server2.requests()[1].json();
    // The thought, then the signed text where it was, then the rest: each once.
    assert_eq!(
        model_parts(&body, 0),
        [
            json!({"thought": true, "text": "Considering.", "thoughtSignature": "SIG_THOUGHT"}),
            json!({"text": "The answer", "thoughtSignature": "SIG_TEXT"}),
            json!({"text": " continues."}),
        ]
    );
    assert_eq!(body.to_string().matches("The answer").count(), 1);
}

#[tokio::test]
async fn usage_cached() {
    let server = Server::start(vec![sse_reply("usage_cached.sse")]).await;
    let p = adapter("google", &server, None);
    let turn = collect(p.stream(&request("gemini-3.8-flash")).await.unwrap())
        .await
        .unwrap();

    assert_eq!(
        turn.usage,
        Some(Usage {
            input: 1000, // promptTokenCount (5000) - cachedContentTokenCount (4000)
            output: 300, // candidatesTokenCount (200) + thoughtsTokenCount (100)
            cache_read: 4000,
            cache_write: 0,
            reasoning: 100, // thoughtsTokenCount
            cost_usd: None,
            response_id: None,
            cache_write_known: false,
        })
    );
}

#[tokio::test]
async fn rate_limit_429_with_retry_delay_in_body() {
    let error_body = json!({
        "error": {
            "code": 429,
            "status": "RESOURCE_EXHAUSTED",
            "message": "Resource has been exhausted (e.g. check quota).",
            "details": [
                {
                    "@type": "type.googleapis.com/google.rpc.RetryInfo",
                    "retryDelay": "15s"
                }
            ]
        }
    })
    .to_string();

    let server = Server::start(vec![Reply::status(429, &error_body)]).await;
    let p = adapter("google", &server, None);
    let before = SystemTime::now();

    let err = p.stream(&request("gemini-3.8-flash")).await.err().unwrap();
    match err {
        ProviderError::RateLimited { reset: Some(reset) } => {
            let delay = reset.duration_since(before).unwrap().as_secs_f64();
            assert!(
                (delay - 15.0).abs() < 2.0,
                "expected ~15s delay, got {delay}"
            );
        }
        other => panic!("expected RateLimited with reset, got {other:?}"),
    }
}

#[tokio::test]
async fn context_too_long_400_invalid_argument() {
    let error_body = json!({
        "error": {
            "code": 400,
            "status": "INVALID_ARGUMENT",
            "message": "Request payload size exceeds the maximum allowed token limit of 1048576"
        }
    })
    .to_string();

    let server = Server::start(vec![Reply::status(400, &error_body)]).await;
    let p = adapter("google", &server, None);

    let err = p.stream(&request("gemini-3.8-flash")).await.err().unwrap();
    assert_eq!(err, ProviderError::ContextTooLong);
}

#[tokio::test]
async fn distinct_stop_reasons_safety_and_recitation() {
    let server = Server::start(vec![sse_reply("safety.sse")]).await;
    let p = adapter("google", &server, None);
    let turn = collect(p.stream(&request("gemini-3.8-flash")).await.unwrap())
        .await
        .unwrap();
    assert_eq!(turn.stop, StopReason::Safety);

    let server = Server::start(vec![sse_reply("recitation.sse")]).await;
    let p = adapter("google", &server, None);
    let turn = collect(p.stream(&request("gemini-3.8-flash")).await.unwrap())
        .await
        .unwrap();
    assert_eq!(turn.stop, StopReason::Recitation);
}

#[tokio::test]
async fn cache_boundary_ignored() {
    let server = Server::start(vec![sse_reply("text.sse")]).await;
    let p = adapter("google", &server, None);
    let mut req = request("gemini-3.8-flash");
    req.cache = vec![
        CacheBoundary::AfterSystem,
        CacheBoundary::AfterTools,
        CacheBoundary::AfterMessage(0),
    ];

    let body = p.body(&req).unwrap();
    assert!(!body.contains("cache_control"), "{body}");
    assert!(!body.contains("cachedContents"), "{body}");
}

#[tokio::test]
async fn list_models() {
    let server = Server::start(vec![Reply::status(
        200,
        r#"{"models":[{"name":"models/gemini-3.8-flash"},{"name":"models/gemini-3.5-pro"}]}"#,
    )])
    .await;
    let p = adapter("google", &server, Some("k"));
    assert_eq!(
        p.list_models().await.unwrap(),
        ["gemini-3.8-flash", "gemini-3.5-pro"]
    );
    assert_eq!(server.requests()[0].path, "/v1/models");
    assert_eq!(server.requests()[0].header(GEMINI_KEY_HEADER), Some("k"));
}
