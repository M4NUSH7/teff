//! Cache lifetimes: what a provider accepts, the fit, the refusal and the resend, and the notice.

mod support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use support::{Reply, Server};
use teff_provider::cache;
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::wire::gemini::Gemini;
use teff_provider::wire::messages::Messages;
use teff_provider::wire::responses::Responses;
use teff_provider::{
    CacheBoundary, CacheTtl, ChatCompletions, ChatRequest, Message, Part, Provider, ProviderEntry,
    ProviderSettings, Registry, Role, Secret, ToolSpec, WireFormat, collect,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};

const BASE: &str = "http://127.0.0.1:9/v1";
const ANTHROPIC: &str = "https://api.anthropic.com/v1";
const OPENROUTER: &str = "https://openrouter.ai/api/v1";
const CLAUDE: &str = "claude-3-7-sonnet-20250219";
const ROUTED: &str = "anthropic/claude-sonnet-4.6";
const M36: CacheTtl = CacheTtl::Other(2160);
const H2: CacheTtl = CacheTtl::Other(7200);

const MESSAGES_REFUSAL: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"cache_control.ttl: Extra inputs are not permitted"}}"#;
const CHAT_REFUSAL: &str = r#"{"error":{"message":"cache_control.ttl: Extra inputs are not permitted","type":"invalid_request_error"}}"#;
const OTHER_400: &str = r#"{"error":{"message":"max_tokens: too large","type":"invalid_request_error"}}"#;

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

/// How many marks of `body` name the lifetime `word`.
fn named(body: &str, word: &str) -> usize {
    marks(body).iter().filter(|m| m["ttl"] == word).count()
}

/// The marks of `body` that name no lifetime at all.
fn unnamed(body: &str) -> usize {
    marks(body).iter().filter(|m| m.get("ttl").is_none()).count()
}

/// The body with every mark replaced by null: what is left must not depend on the lifetime.
fn bare(body: &str) -> Value {
    fn clear(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, x) in m.iter_mut() {
                    if k == "cache_control" {
                        *x = Value::Null;
                    } else {
                        clear(x);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(clear),
            _ => {}
        }
    }
    let mut v: Value = serde_json::from_str(body).unwrap();
    clear(&mut v);
    v
}

fn messages_ok() -> Reply {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/messages/text.sse");
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: std::fs::read(&path).unwrap(),
        drop_after: None,
    }
}

fn messages_wire(base: &str) -> Messages {
    Messages::new(entry("anthropic", base, WireFormat::Messages), Some(Secret::new("k")))
        .unwrap()
        .with_retry(FAST)
}

fn chat_wire(base: &str) -> ChatCompletions {
    ChatCompletions::new(entry("openrouter", base, WireFormat::ChatCompletions), Some(Secret::new("k")))
        .unwrap()
        .with_retry(FAST)
}

/// The address of `host` on the mock server of `base`, and a client that reaches it there.
fn routed(host: &str, base: &str) -> (String, reqwest::Client) {
    let port: u16 = base
        .rsplit(':')
        .next()
        .and_then(|rest| rest.split('/').next())
        .and_then(|port| port.parse().ok())
        .expect("a port");
    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve(host, SocketAddr::from(([127, 0, 0, 1], port)))
        .build()
        .expect("a client");
    (format!("http://{host}:{port}/v1"), client)
}

/// One request that must be answered.
async fn ask(p: &dyn Provider, req: &ChatRequest) {
    collect(p.stream(req).await.unwrap()).await.unwrap();
}

#[test]
fn fit_takes_the_next_longer_one() {
    let both = [CacheTtl::FiveMinutes, CacheTtl::OneHour];
    let rows = [
        (CacheTtl::Other(120), CacheTtl::FiveMinutes),
        (CacheTtl::FiveMinutes, CacheTtl::FiveMinutes),
        (CacheTtl::Other(360), CacheTtl::OneHour),
        (M36, CacheTtl::OneHour),
        (CacheTtl::OneHour, CacheTtl::OneHour),
        (CacheTtl::Other(10800), CacheTtl::OneHour),
        (CacheTtl::Other(86400), CacheTtl::OneHour),
    ];
    for (asked, want) in rows {
        assert_eq!(cache::fit(asked, &both), want, "{asked:?} against 5m and 1h");
        assert_eq!(cache::fit(asked, &[]), asked, "{asked:?} against nothing known");
    }
    // Only one stop known: the next longer one, else the longest.
    assert_eq!(cache::fit(CacheTtl::Other(120), &[CacheTtl::OneHour]), CacheTtl::OneHour);
    assert_eq!(cache::fit(CacheTtl::OneHour, &[CacheTtl::FiveMinutes]), CacheTtl::FiveMinutes);
}

#[test]
fn known_hosts_get_an_accepted_value() {
    let anthropic = entry("anthropic", ANTHROPIC, WireFormat::Messages);
    let openrouter = entry("openrouter", OPENROUTER, WireFormat::ChatCompletions);
    let both = vec![CacheTtl::FiveMinutes, CacheTtl::OneHour];
    assert_eq!(cache::accepted(&anthropic.model_or_default(CLAUDE), &anthropic).to_vec(), both);
    assert_eq!(cache::accepted(&openrouter.model_or_default(ROUTED), &openrouter).to_vec(), both);
    let local = entry("anthropic", BASE, WireFormat::Messages);
    assert!(cache::accepted(&local.model_or_default(CLAUDE), &local).is_empty(), "nothing is known of another address");

    let m = Messages::new(anthropic, None).unwrap();
    let c = ChatCompletions::new(openrouter, None).unwrap();
    let messages = |ttl: CacheTtl| m.body(&request(CLAUDE, ttl)).unwrap();
    let chat = |ttl: CacheTtl| c.body(&request(ROUTED, ttl)).unwrap();
    let wires: [&dyn Fn(CacheTtl) -> String; 2] = [&messages, &chat];
    for body in wires {
        assert_eq!(body(M36), body(CacheTtl::OneHour), "36m becomes 1h");
        assert_eq!(body(H2), body(CacheTtl::OneHour), "2h becomes 1h");
        assert_eq!(body(CacheTtl::Other(86400)), body(CacheTtl::OneHour), "24h becomes 1h");
        assert_eq!(body(CacheTtl::Other(120)), body(CacheTtl::FiveMinutes), "2m becomes 5m");
        assert!(!body(M36).contains("36m"), "the body never holds 36m");
    }
}

#[test]
fn unknown_endpoint_gets_the_asked_value() {
    let m = Messages::new(entry("anthropic", BASE, WireFormat::Messages), None).unwrap();
    let c = ChatCompletions::new(entry("openrouter", BASE, WireFormat::ChatCompletions), None).unwrap();
    for (ttl, word) in [(M36, "36m"), (H2, "2h")] {
        let body = m.body(&request(CLAUDE, ttl)).unwrap();
        assert_eq!(named(&body, word), 2, "messages {word}: {:?}", marks(&body));
        assert_eq!(unnamed(&body), 2, "messages {word}: {:?}", marks(&body));
        let body = c.body(&request(ROUTED, ttl)).unwrap();
        assert_eq!(named(&body, word), 1, "chat {word}: {:?}", marks(&body));
        assert_eq!(unnamed(&body), 2, "chat {word}: {:?}", marks(&body));
    }
}

/// The 400 names `ttl`, then success: the resend carries `1h`, and the next request needs no resend.
async fn refused_then_kept(p: &dyn Provider, model: &str, server: &Server, per_body: usize) {
    let req = request(model, M36);
    ask(p, &req).await;
    let sent = server.requests();
    assert_eq!(sent.len(), 2, "one resend");
    assert_eq!(named(&sent[0].body, "36m"), per_body, "first the asked value");
    assert_eq!(named(&sent[1].body, "1h"), per_body, "then the fitted one: {:?}", marks(&sent[1].body));
    assert_eq!(named(&sent[1].body, "36m"), 0);
    ask(p, &req).await;
    let sent = server.requests();
    assert_eq!(sent.len(), 3, "the next request is right at once");
    assert_eq!(named(&sent[2].body, "1h"), per_body, "{:?}", marks(&sent[2].body));
}

#[tokio::test]
async fn refused_value_is_fitted_and_kept() {
    let server = Server::start(vec![Reply::status(400, MESSAGES_REFUSAL), messages_ok()]).await;
    refused_then_kept(&messages_wire(&server.base), CLAUDE, &server, 2).await;
    let server = Server::start(vec![Reply::status(400, CHAT_REFUSAL), Reply::sse("text.sse")]).await;
    refused_then_kept(&chat_wire(&server.base), ROUTED, &server, 1).await;
}

/// Two refusals: the third request names no lifetime, and so does every later one.
async fn two_then_unnamed(p: &dyn Provider, model: &str, server: &Server, per_body: usize) {
    let req = request(model, M36);
    ask(p, &req).await;
    let sent = server.requests();
    assert_eq!(sent.len(), 3, "at most two resends");
    assert_eq!(named(&sent[0].body, "36m"), per_body);
    assert_eq!(named(&sent[1].body, "1h"), per_body);
    let last = &sent[2].body;
    assert!(!last.contains(r#""ttl""#), "the last one names no lifetime: {:?}", marks(last));
    assert!(unnamed(last) > 0, "the marks stay");
    ask(p, &req).await;
    let sent = server.requests();
    assert_eq!(sent.len(), 4, "no refusal again");
    assert!(!sent[3].body.contains(r#""ttl""#), "{:?}", marks(&sent[3].body));
}

#[tokio::test]
async fn two_refusals_end_without_a_name() {
    let refusal = Reply::status(400, MESSAGES_REFUSAL);
    let server = Server::start(vec![refusal.clone(), refusal, messages_ok()]).await;
    two_then_unnamed(&messages_wire(&server.base), CLAUDE, &server, 2).await;
    let refusal = Reply::status(400, CHAT_REFUSAL);
    let server = Server::start(vec![refusal.clone(), refusal, Reply::sse("text.sse")]).await;
    two_then_unnamed(&chat_wire(&server.base), ROUTED, &server, 1).await;
}

#[tokio::test]
async fn other_400_is_not_resent() {
    let server = Server::start(vec![Reply::status(400, OTHER_400)]).await;
    let p = messages_wire(&server.base);
    assert!(p.stream(&request(CLAUDE, M36)).await.is_err());
    assert_eq!(server.requests().len(), 1, "messages");
    assert!(p.take_notices().is_empty());

    let server = Server::start(vec![Reply::status(400, OTHER_400)]).await;
    let p = chat_wire(&server.base);
    assert!(p.stream(&request(ROUTED, M36)).await.is_err());
    assert_eq!(server.requests().len(), 1, "chat");
    assert!(p.take_notices().is_empty());
}

/// The notice comes with the answered request, once; the same value says nothing again.
async fn told_once(p: &dyn Provider, model: &str, said: String) {
    let req = request(model, M36);
    ask(p, &req).await;
    assert_eq!(p.take_notices(), [said]);
    assert!(p.take_notices().is_empty(), "drained once");
    ask(p, &req).await;
    assert!(p.take_notices().is_empty(), "the same value says nothing again");
}

#[tokio::test]
async fn user_is_told_once() {
    // A known address, reached on the mock server: the provider keeps caches of 5 minutes or 1 hour.
    let server = Server::start(vec![messages_ok()]).await;
    let (base, client) = routed("api.anthropic.com", &server.base);
    let e = entry("anthropic", &base, WireFormat::Messages);
    let said = format!("36 minutes: {} keeps a cache for 5 minutes or 1 hour; using 1 hour", e.name);
    let p = Messages::with_client(e, Some(Secret::new("k")), client).with_retry(FAST);
    told_once(&p, CLAUDE, said).await;
    ask(&p, &request(CLAUDE, CacheTtl::OneHour)).await;
    ask(&p, &request(CLAUDE, CacheTtl::FiveMinutes)).await;
    assert!(p.take_notices().is_empty(), "an accepted lifetime says nothing");

    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let (base, client) = routed("openrouter.ai", &server.base);
    let e = entry("openrouter", &base, WireFormat::ChatCompletions);
    let said = format!("36 minutes: {} keeps a cache for 5 minutes or 1 hour; using 1 hour", e.name);
    let p = ChatCompletions::with_client(e, Some(Secret::new("k")), client).with_retry(FAST);
    told_once(&p, ROUTED, said).await;

    // An endpoint that refuses the value: the sentence of a refusal.
    let server = Server::start(vec![Reply::status(400, MESSAGES_REFUSAL), messages_ok()]).await;
    let e = entry("anthropic", &server.base, WireFormat::Messages);
    let said = format!("36 minutes: {} refused this cache lifetime; using 1 hour", e.name);
    let p = Messages::new(e, Some(Secret::new("k"))).unwrap().with_retry(FAST);
    told_once(&p, CLAUDE, said).await;

    let server = Server::start(vec![Reply::status(400, CHAT_REFUSAL), Reply::sse("text.sse")]).await;
    let e = entry("openrouter", &server.base, WireFormat::ChatCompletions);
    let said = format!("36 minutes: {} refused this cache lifetime; using 1 hour", e.name);
    let p = ChatCompletions::new(e, Some(Secret::new("k"))).unwrap().with_retry(FAST);
    told_once(&p, ROUTED, said).await;
}

#[test]
fn five_minutes_and_one_hour_keep_their_bytes() {
    let m_known = Messages::new(entry("anthropic", ANTHROPIC, WireFormat::Messages), None).unwrap();
    let m_local = Messages::new(entry("anthropic", BASE, WireFormat::Messages), None).unwrap();
    let c_known = ChatCompletions::new(entry("openrouter", OPENROUTER, WireFormat::ChatCompletions), None).unwrap();
    let c_local = ChatCompletions::new(entry("openrouter", BASE, WireFormat::ChatCompletions), None).unwrap();
    let mk = |ttl: CacheTtl| m_known.body(&request(CLAUDE, ttl)).unwrap();
    let ml = |ttl: CacheTtl| m_local.body(&request(CLAUDE, ttl)).unwrap();
    let ck = |ttl: CacheTtl| c_known.body(&request(ROUTED, ttl)).unwrap();
    let cl = |ttl: CacheTtl| c_local.body(&request(ROUTED, ttl)).unwrap();
    let wires: [(&dyn Fn(CacheTtl) -> String, usize); 4] = [(&mk, 2), (&ml, 2), (&ck, 1), (&cl, 1)];
    for (body, per_body) in wires {
        let five = body(CacheTtl::FiveMinutes);
        let all = marks(&five);
        assert!(!all.is_empty());
        assert!(all.iter().all(|m| *m == json!({"type": "ephemeral"})), "{all:?}");
        assert_eq!(body(CacheTtl::default()), five, "an unset value is 5m");
        let hour = body(CacheTtl::OneHour);
        assert_eq!(named(&hour, "1h"), per_body, "{:?}", marks(&hour));
        assert_eq!(marks(&hour).len(), all.len());
        assert_eq!(bare(&hour), bare(&five), "only the marks differ");
    }
    for ttl in [CacheTtl::FiveMinutes, CacheTtl::OneHour] {
        assert_eq!(mk(ttl), ml(ttl), "messages: a known and an unknown address agree on {ttl:?}");
        assert_eq!(ck(ttl), cl(ttl), "chat: a known and an unknown address agree on {ttl:?}");
    }
}

#[test]
fn implicit_wires_do_not_change() {
    let responses = Responses::new(entry("openai", "https://api.openai.com/v1", WireFormat::Responses), None).unwrap();
    let gemini = Gemini::new(
        entry("google", "https://generativelanguage.googleapis.com/v1beta", WireFormat::Gemini),
        None,
    )
    .unwrap();
    let bodies = |f: &dyn Fn(&ChatRequest) -> String, model: &str| {
        let plain = ChatRequest {
            cache: Vec::new(),
            ..request(model, CacheTtl::FiveMinutes)
        };
        let base = f(&plain);
        for ttl in [M36, H2, CacheTtl::OneHour] {
            let body = f(&request(model, ttl));
            assert_eq!(body, base, "{model} with {ttl:?}");
            assert!(!body.contains("36m") && !body.contains("2h"), "{body}");
        }
        assert!(!base.contains("cache_control"), "{base}");
    };
    bodies(&|r| responses.body(r).unwrap(), "gpt-5");
    bodies(&|r| gemini.body(r).unwrap(), "gemini-3.8-flash");
    assert!(responses.take_notices().is_empty() && gemini.take_notices().is_empty(), "nothing is said");
}
