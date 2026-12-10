//! The capability probe and the catalogue refresh against the local replay server.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use support::{Reply, Server};
use teff_provider::catalogue::{Price, embedded};
use teff_provider::probe::{
    self, CapabilityFile, CapabilityRecord, DecisionsProbe, LastCheck, ProbeOptions, check_provider,
    check_provider_with_decisions,
};
use teff_provider::{ModelSettings, ProviderEntry, ProviderSettings, Registry, Secret, WireFormat};

const KEY: &str = "sk-probe-secret-123";

/// A provider `gw` served by `server`, with the given `(model, input price, output price)`.
fn entry(server: &Server, models: &[(&str, f64, f64)]) -> ProviderEntry {
    let models = models
        .iter()
        .map(|(id, input, output)| {
            (
                id.to_string(),
                ModelSettings {
                    image_input: None,
                    price: Some(Price {
                        input: *input,
                        output: *output,
                        cache_read: None,
                        cache_write: None,
                    }),
                    context: Some(8000),
                },
            )
        })
        .collect();
    let settings = BTreeMap::from([(
        "gw".to_string(),
        ProviderSettings {
            base_url: Some(server.base.clone()),
            format: Some(WireFormat::ChatCompletions),
            models,
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider("gw")
        .unwrap()
        .clone()
}

fn models_reply(ids: &[&str]) -> Reply {
    let data: Vec<_> = ids
        .iter()
        .map(|id| format!("{{\"id\":\"{id}\"}}"))
        .collect();
    Reply::status(200, &format!("{{\"data\":[{}]}}", data.join(",")))
}

fn sse(chunks: &[&str]) -> Reply {
    let body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: (body + "data: [DONE]\n\n").into_bytes(),
        drop_after: None,
    }
}

/// A streamed reply that calls the probe tool, with usage in the last chunk.
fn tool_call_reply() -> Reply {
    sse(&[
        r#"{"id":"c","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"report","arguments":""}}]},"finish_reason":null}]}"#,
        r#"{"id":"c","model":"m","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"status\":\"ok\"}"}}]},"finish_reason":null}]}"#,
        r#"{"id":"c","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
        r#"{"id":"c","model":"m","choices":[],"usage":{"prompt_tokens":30,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":10}}}"#,
    ])
}

fn opts() -> ProbeOptions {
    ProbeOptions {
        timeout: Duration::from_secs(20),
        ..Default::default()
    }
}

async fn check(
    server: &Server,
    models: &[(&str, f64, f64)],
    opts: &ProbeOptions,
) -> probe::ProviderReport {
    let key = Secret::new(KEY);
    check_provider(&entry(server, models), Some(&key), opts, SystemTime::now()).await
}

#[tokio::test]
async fn probes_the_cheapest_model_with_one_streamed_tool_request() {
    let server = Server::start(vec![models_reply(&["pricey", "cheap"]), tool_call_reply()]).await;
    let report = check(
        &server,
        &[("pricey", 1.0, 2.0), ("cheap", 0.0, 0.0)],
        &opts(),
    )
    .await;

    assert!(report.ok(), "{:?}", report.formats);
    assert_eq!(report.listed, Ok(2));
    let [format] = report.formats.as_slice() else {
        panic!("one wire format expected: {:?}", report.formats)
    };
    assert_eq!(format.format, WireFormat::ChatCompletions);
    assert_eq!(format.model.as_deref(), Some("cheap"));
    assert_eq!(
        (
            format.tokens.input,
            format.tokens.output,
            format.tokens.cache_read
        ),
        (20, 7, 10)
    );
    let line = &report.lines()[0];
    assert!(line.starts_with("ok"), "{line}");
    assert!(
        line.contains("gw  chat_completions  cheap; 2 models; streaming ok; tool call ok"),
        "{line}"
    );
    assert!(line.contains("tokens in 20 out 7"), "{line}");

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "one model list and one probe");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/v1/models")
    );
    assert_eq!(requests[1].path, "/v1/chat/completions");
    assert_eq!(
        requests[1].header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    let body = requests[1].json();
    assert_eq!(body["model"], "cheap");
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"][0]["function"]["name"], "report");

    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    let record = file.get("gw", "cheap").unwrap();
    assert!(record.streaming && record.tool_calls && record.error.is_none());
    assert_eq!(record.parallel_tool_calls, None);
    assert_eq!(record.usage_fields, ["input", "output", "cache_read"]);
    assert_eq!(record.format, WireFormat::ChatCompletions);
    assert_eq!(file.last_check("gw").map(|c| c.ok), Some(true));
}

#[tokio::test]
async fn model_flag_overrides_the_choice() {
    let server = Server::start(vec![models_reply(&["pricey", "cheap"]), tool_call_reply()]).await;
    let only = ProbeOptions {
        model: Some("pricey".into()),
        ..opts()
    };
    let report = check(&server, &[("pricey", 1.0, 2.0), ("cheap", 0.0, 0.0)], &only).await;
    assert!(report.ok());
    assert_eq!(report.formats[0].model.as_deref(), Some("pricey"));
    assert_eq!(server.requests()[1].json()["model"], "pricey");
}

#[tokio::test]
async fn a_bad_key_fails_every_format_without_probing() {
    let server = Server::start(vec![Reply::status(
        401,
        r#"{"error":{"message":"bad key"}}"#,
    )])
    .await;
    let report = check(&server, &[("cheap", 0.0, 0.0)], &opts()).await;

    assert!(!report.ok());
    assert!(report.listed.is_err());
    assert_eq!(report.lines(), ["fail  gw  chat_completions  auth"]);
    assert_eq!(
        server.requests().len(),
        1,
        "no probe after a failed model list"
    );
    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    assert_eq!(
        file.get("gw", "cheap").unwrap().error.as_deref(),
        Some("auth")
    );
    assert_eq!(file.last_check("gw").map(|c| c.ok), Some(false));
}

#[tokio::test]
async fn a_rate_limited_model_gives_way_to_the_next_cheapest() {
    let server = Server::start(vec![
        models_reply(&["cheap", "pricey"]),
        Reply::status(429, r#"{"error":{"message":"slow down"}}"#),
        tool_call_reply(),
    ])
    .await;
    let report = check(
        &server,
        &[("pricey", 1.0, 2.0), ("cheap", 0.0, 0.0)],
        &opts(),
    )
    .await;

    assert!(report.ok(), "{:?}", report.formats);
    assert_eq!(report.formats[0].model.as_deref(), Some("pricey"));
    let models: Vec<_> = server
        .requests()
        .iter()
        .skip(1)
        .map(|r| r.json()["model"].clone())
        .collect();
    assert_eq!(models, ["cheap", "pricey"]);

    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    assert_eq!(
        file.get("gw", "cheap").unwrap().error.as_deref(),
        Some("rate limited")
    );
    assert!(file.get("gw", "pricey").unwrap().error.is_none());
    // The passing candidate covers the format despite the earlier rate-limited candidate.
    assert_eq!(file.last_check("gw").map(|c| c.ok), Some(true));
}

fn capability_record(at: u64, format: WireFormat, error: Option<&str>) -> CapabilityRecord {
    CapabilityRecord {
        checked_at: at,
        streaming: error.is_none(),
        tool_calls: error.is_none(),
        decisions: None,
        parallel_tool_calls: None,
        usage_fields: vec![],
        format,
        error: error.map(String::from),
    }
}

#[test]
fn last_check_is_false_when_a_format_never_succeeds() {
    let mut file = CapabilityFile::default();
    file.insert("gw", "chat", capability_record(200, WireFormat::ChatCompletions, None));
    file.insert("gw", "messages", capability_record(200, WireFormat::Messages, Some("bad request")));
    file.insert("gw", "messages2", capability_record(200, WireFormat::Messages, Some("rate limited")));
    assert_eq!(file.last_check("gw"), Some(LastCheck { at: 200, ok: false }));
    file.insert("gw", "messages3", capability_record(200, WireFormat::Messages, None));
    assert_eq!(file.last_check("gw"), Some(LastCheck { at: 200, ok: true }));
}

#[test]
fn last_check_ignores_older_runs() {
    let mut file = CapabilityFile::default();
    file.insert("gw", "old", capability_record(100, WireFormat::Messages, Some("auth")));
    file.insert("gw", "new", capability_record(200, WireFormat::ChatCompletions, None));
    file.insert("other", "model", capability_record(300, WireFormat::Messages, Some("auth")));
    assert_eq!(file.last_check("gw"), Some(LastCheck { at: 200, ok: true }));
    file.insert("gw", "failed", capability_record(300, WireFormat::ChatCompletions, Some("auth")));
    assert_eq!(file.last_check("gw"), Some(LastCheck { at: 300, ok: false }));
}

#[tokio::test]
async fn a_model_the_key_cannot_use_gives_way_once_the_list_accepted_the_key() {
    let server = Server::start(vec![
        models_reply(&["cheap", "pricey"]),
        Reply::status(
            403,
            r#"{"error":{"message":"This token has no access to model cheap"}}"#,
        ),
        tool_call_reply(),
    ])
    .await;
    let report = check(
        &server,
        &[("pricey", 1.0, 2.0), ("cheap", 0.0, 0.0)],
        &opts(),
    )
    .await;

    assert!(report.ok(), "{:?}", report.formats);
    assert_eq!(report.formats[0].model.as_deref(), Some("pricey"));
    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    assert_eq!(
        file.get("gw", "cheap").unwrap().error.as_deref(),
        Some("auth (the key, or its access to this model, was refused)")
    );
}

#[tokio::test]
async fn a_model_that_never_calls_the_tool_fails_and_is_recorded_as_incapable() {
    let server = Server::start(vec![models_reply(&["a", "b"]), Reply::sse("text.sse")]).await;
    let report = check(&server, &[("a", 0.0, 0.0), ("b", 0.0, 0.0)], &opts()).await;

    assert!(!report.ok());
    let line = &report.lines()[0];
    assert!(line.starts_with("fail"), "{line}");
    assert!(
        line.contains("no tool call returned") && line.contains("tried 2 models"),
        "{line}"
    );

    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    let record = file.get("gw", "a").unwrap();
    assert!(record.streaming && !record.tool_calls && record.conclusive());

    let mut registry = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
    let mut fresh = CapabilityFile::default();
    fresh.insert("openrouter", "vendor/model", record.clone());
    registry.apply_capabilities(&fresh);
    assert!(
        !registry
            .model("openrouter", "vendor/model")
            .unwrap()
            .caps
            .tools
    );
}

#[tokio::test]
async fn the_key_never_reaches_the_output_or_the_records() {
    let echo = format!(r#"{{"error":{{"message":"invalid request for key {KEY}"}}}}"#);
    let server = Server::start(vec![models_reply(&["a"]), Reply::status(400, &echo)]).await;
    let report = check(&server, &[("a", 0.0, 0.0)], &opts()).await;

    assert!(!report.ok());
    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    let everything = format!(
        "{:?} {} {}",
        report.lines(),
        serde_json::to_string(&file).unwrap(),
        report
            .formats
            .iter()
            .map(|f| f.detail.clone())
            .collect::<String>()
    );
    assert!(everything.contains("bad request"), "{everything}");
    assert!(!everything.contains(KEY), "{everything}");
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("teff-probe-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn refresh_writes_the_cached_catalogue_the_registry_then_uses() {
    let source = r#"{
        "acme": {"id": "acme", "name": "Acme", "npm": "@ai-sdk/openai-compatible",
                 "api": "https://acme.example/v1", "env": ["ACME_API_KEY"],
                 "models": {"fast": {"id": "fast", "tool_call": true,
                                     "limit": {"context": 1000, "output": 100},
                                     "cost": {"input": 0.0, "output": 0.0}}}}
    }"#;
    let server = Server::start(vec![Reply::status(200, source)]).await;
    let dir = scratch("refresh");
    let client = teff_provider::http::client().unwrap();

    let report = probe::refresh_catalogue(&client, &format!("{}/api.json", server.base), &dir)
        .await
        .unwrap();
    assert_eq!((report.kept_providers, report.kept_models), (1, 1));
    let cached = probe::cached_catalogue(&dir, None).expect("cache/catalogue.json is written");
    // the refreshed source plus the hand-added entries (catalogue/added.json, 32/01)
    assert_eq!(cached.providers.len(), 1 + teff_provider::catalogue::added().len());
    assert!(teff_provider::catalogue::added().iter().all(|a| cached.provider(&a.id).is_some()));
    assert_eq!(
        cached.provider("acme").unwrap().base_url,
        "https://acme.example/v1"
    );

    let registry = Registry::load(&dir, &BTreeMap::new()).unwrap();
    assert!(registry.provider("acme").is_some());
    assert!(
        registry.provider("openrouter").is_none(),
        "the cache replaces the snapshot"
    );

    // A failed refresh leaves the cache alone.
    let bad = Server::start(vec![Reply::status(500, "nope")]).await;
    assert!(
        probe::refresh_catalogue(&client, &format!("{}/api.json", bad.base), &dir)
            .await
            .is_err()
    );
    assert!(probe::cached_catalogue(&dir, None).is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

const DECISIONS_PROBE: &str = include_str!("fixtures/decisions/probe.json");

async fn check_decisions(
    server: &Server,
    models: &[(&str, f64, f64)],
    judge: &str,
) -> probe::ProviderReport {
    let key = Secret::new(KEY);
    let roles = vec![judge.to_string()];
    check_provider_with_decisions(
        &entry(server, models),
        Some(&key),
        &opts(),
        SystemTime::now(),
        &DecisionsProbe {
            catalogue: embedded(),
            settings: None,
            models: &roles,
        },
    )
    .await
}

#[tokio::test]
async fn a_judge_model_probed_only_for_decisions_keeps_its_tools() {
    let server = Server::start(vec![
        models_reply(&["fmt", "judge"]),
        tool_call_reply(),
        Reply::status(200, DECISIONS_PROBE),
    ])
    .await;
    let report = check_decisions(&server, &[("fmt", 0.0, 0.0), ("judge", 1.0, 2.0)], "judge").await;
    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    let record = file.get("gw", "judge").unwrap().clone();
    assert_eq!(record.decisions, Some(true));
    assert!(!record.conclusive());

    let mut registry = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
    let id = registry
        .provider("openrouter")
        .unwrap()
        .models
        .iter()
        .find(|m| m.caps.tools)
        .expect("the embedded openrouter catalogue lists a tool-capable model")
        .id
        .clone();
    let mut fresh = CapabilityFile::default();
    fresh.insert("openrouter", &id, record);
    registry.apply_capabilities(&fresh);
    assert!(registry.model("openrouter", &id).unwrap().caps.tools);
}

#[tokio::test]
async fn a_failed_decisions_probe_leaves_a_format_ok_record_conclusive() {
    let server = Server::start(vec![
        models_reply(&["fmt"]),
        tool_call_reply(),
        Reply::status(
            200,
            &DECISIONS_PROBE.replace("\"noul\":0.9", "\"noul\":0.2"),
        ),
    ])
    .await;
    let report = check_decisions(&server, &[("fmt", 0.0, 0.0)], "fmt").await;
    assert!(!report.decisions[0].ok);
    let mut file = CapabilityFile::default();
    report.apply(&mut file);
    let record = file.get("gw", "fmt").unwrap();
    assert_eq!(record.decisions, Some(false));
    assert!(record.error.is_none() && record.tool_calls && record.conclusive());
}
