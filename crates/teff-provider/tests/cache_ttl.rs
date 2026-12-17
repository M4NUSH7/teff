//! The cache ttl per wire format, the ttl-refused resend, and `cache::{mode, min_prefix}`.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use support::{Reply, Server};
use teff_provider::cache::{self, CacheMode};
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::wire::gemini::Gemini;
use teff_provider::wire::messages::Messages;
use teff_provider::wire::responses::Responses;
use teff_provider::{
    CacheBoundary, CacheTtl, Capabilities, ChatCompletions, ChatRequest, Message, ModelEntry,
    Part, Price, Provider, ProviderEntry, ProviderSettings, Registry, Role, Secret, ToolSpec,
    WireFormat, collect,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};

const BASE: &str = "http://127.0.0.1:9/v1";

fn entry(id: &str, base: &str, format: WireFormat) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings {
            base_url: Some(base.to_string()),
            format: Some(format),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

/// System, tools, three messages, and a mark at every place a mark can go.
fn request(model: &str, ttl: CacheTtl) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        system: vec![Part::Text("You are terse.".into())],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Reads a file.".into(),
            schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }],
        messages: vec![
            Message::user("first"),
            Message {
                role: Role::Assistant,
                parts: vec![Part::Text("ok".into())],
            },
            Message::user("second"),
        ],
        cache: vec![
            CacheBoundary::AfterTools,
            CacheBoundary::AfterSystem,
            CacheBoundary::AfterMessage(1),
            CacheBoundary::AfterMessage(2),
        ],
        cache_ttl: ttl,
        ..Default::default()
    }
}

/// Every `cache_control` object in a body, wherever it sits.
fn marks(body: &str) -> Vec<Value> {
    fn walk(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                for (k, v) in m {
                    if k == "cache_control" {
                        out.push(v.clone());
                    } else {
                        walk(v, out);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&serde_json::from_str(body).unwrap(), &mut out);
    out
}

const CLAUDE: &str = "claude-3-7-sonnet-20250219";

#[test]
fn messages_marks_name_the_one_hour_ttl_and_never_the_default() {
    let p = Messages::new(entry("anthropic", BASE, WireFormat::Messages), None).unwrap();
    let hour = marks(&p.body(&request(CLAUDE, CacheTtl::OneHour)).unwrap());
    assert_eq!(hour.len(), 4, "{hour:?}");
    assert_eq!(hour.iter().filter(|m| m["ttl"] == "1h").count(), 2, "{hour:?}");
    assert_eq!(hour.iter().filter(|m| m.get("ttl").is_none()).count(), 2, "{hour:?}");
    let five = marks(&p.body(&request(CLAUDE, CacheTtl::FiveMinutes)).unwrap());
    assert_eq!(five.len(), 4);
    assert!(five.iter().all(|m| *m == json!({"type": "ephemeral"})), "{five:?}");
}

fn sse(name: &str) -> Reply {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/messages").join(name);
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: std::fs::read(&path).unwrap(),
        drop_after: None,
    }
}

#[tokio::test]
async fn a_refused_ttl_is_resent_once_without_it_and_noted() {
    let refused = Reply::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"cache_control.ttl: Extra inputs are not permitted"}}"#,
    );
    let server = Server::start(vec![refused, sse("text.sse")]).await;
    let p = Messages::new(entry("anthropic", &server.base, WireFormat::Messages), Some(Secret::new("k")))
        .unwrap()
        .with_retry(FAST);
    let req = request(CLAUDE, CacheTtl::OneHour);
    let turn = collect(p.stream(&req).await.unwrap()).await.unwrap();
    assert!(!turn.message.parts.is_empty(), "the resend answered");

    let sent = server.requests();
    assert_eq!(sent.len(), 2, "one resend");
    assert_eq!(marks(&sent[0].body).iter().filter(|m| m["ttl"] == "1h").count(), 2);
    let second = marks(&sent[1].body);
    assert_eq!(second.len(), 4, "the marks stay");
    assert!(second.iter().all(|m| *m == json!({"type": "ephemeral"})), "{second:?}");
    assert_eq!(p.notices(), ["1 hour: Anthropic refused this cache lifetime; using 5 minutes".to_string()]);

    // The model keeps the default from then on: no second refusal.
    collect(p.stream(&req).await.unwrap()).await.unwrap();
    let sent = server.requests();
    assert_eq!(sent.len(), 3);
    assert!(marks(&sent[2].body).iter().all(|m| m.get("ttl").is_none()));
}

#[tokio::test]
async fn a_400_that_is_not_about_the_ttl_is_not_resent() {
    let server = Server::start(vec![Reply::status(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: too large"}}"#,
    )])
    .await;
    let p = Messages::new(entry("anthropic", &server.base, WireFormat::Messages), Some(Secret::new("k")))
        .unwrap()
        .with_retry(FAST);
    assert!(p.stream(&request(CLAUDE, CacheTtl::OneHour)).await.is_err());
    assert_eq!(server.requests().len(), 1);
    assert!(p.notices().is_empty());
}

#[test]
fn chat_names_the_ttl_only_for_models_that_take_marks() {
    let p = ChatCompletions::new(entry("openrouter", BASE, WireFormat::ChatCompletions), None).unwrap();
    let marked = "anthropic/claude-sonnet-4.6";
    let hour = marks(&p.body(&request(marked, CacheTtl::OneHour)).unwrap());
    assert!(!hour.is_empty());
    assert_eq!(hour.iter().filter(|m| m["ttl"] == "1h").count(), 1, "{hour:?}");
    assert_eq!(hour.iter().filter(|m| m.get("ttl").is_none()).count(), 2, "{hour:?}");
    let five = marks(&p.body(&request(marked, CacheTtl::FiveMinutes)).unwrap());
    assert_eq!(five.len(), hour.len());
    assert!(five.iter().all(|m| *m == json!({"type": "ephemeral"})), "{five:?}");

    // A model that caches by itself (or not at all) gets no marks, whatever the ttl.
    for ttl in [CacheTtl::OneHour, CacheTtl::FiveMinutes] {
        let body = p.body(&request("vendor/plain-model", ttl)).unwrap();
        assert!(!body.contains("cache_control") && !body.contains("ttl"), "{body}");
    }
}

#[test]
fn responses_and_gemini_bodies_do_not_depend_on_the_policy() {
    let responses = Responses::new(entry("openai", BASE, WireFormat::Responses), None).unwrap();
    let gemini = Gemini::new(entry("google", BASE, WireFormat::Gemini), None).unwrap();
    let bodies = |f: &dyn Fn(&ChatRequest) -> String, model: &str| {
        let plain = ChatRequest {
            cache: Vec::new(),
            ..request(model, CacheTtl::FiveMinutes)
        };
        let base = f(&plain);
        for ttl in [CacheTtl::FiveMinutes, CacheTtl::OneHour] {
            assert_eq!(f(&request(model, ttl)), base, "{model} with {ttl:?}");
        }
        assert!(!base.contains("cache_control"), "{base}");
    };
    bodies(&|r| responses.body(r).unwrap(), "gpt-5");
    bodies(&|r| gemini.body(r).unwrap(), "gemini-3.8-flash");
}

fn model(id: &str, format: WireFormat, breakpoints: bool, cache_read: Option<f64>) -> ModelEntry {
    ModelEntry {
        id: id.into(),
        format,
        base_url: None,
        context: 0,
        max_output: 0,
        price: Some(Price {
            input: 1.0,
            output: 1.0,
            cache_read,
            cache_write: None,
        }),
        caps: Capabilities {
            cache_breakpoints: breakpoints,
            ..Default::default()
        },
    }
}

#[test]
fn mode_and_minimum_per_format() {
    let remote = entry("openrouter", "https://openrouter.ai/api/v1", WireFormat::ChatCompletions);
    assert!(!remote.local);
    let local = ProviderEntry {
        local: true,
        ..remote.clone()
    };
    let rows = [
        (model("claude-sonnet-4-6", WireFormat::Messages, false, None), CacheMode::Explicit, 1024),
        (model("claude-haiku-4-5", WireFormat::Messages, false, None), CacheMode::Explicit, 4096),
        (model("anthropic/claude-sonnet-4.6", WireFormat::ChatCompletions, true, None), CacheMode::Explicit, 1024),
        (model("anthropic/claude-haiku-4.5", WireFormat::ChatCompletions, true, None), CacheMode::Explicit, 4096),
        (model("vendor/cached", WireFormat::ChatCompletions, false, Some(0.1)), CacheMode::Implicit, 1024),
        (model("vendor/plain", WireFormat::ChatCompletions, false, None), CacheMode::None, 0),
        (model("gpt-5", WireFormat::Responses, false, None), CacheMode::Implicit, 1024),
        (model("gemini-3.8-flash", WireFormat::Gemini, false, None), CacheMode::Implicit, 4096),
    ];
    for (entry, mode, min) in &rows {
        assert_eq!(cache::mode(entry, &remote), *mode, "{}", entry.id);
        assert_eq!(cache::min_prefix(entry), *min, "{}", entry.id);
        assert_eq!(cache::mode(entry, &local), CacheMode::None, "local {}", entry.id);
    }
}
