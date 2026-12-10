mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::wire::{messages::Messages, responses};
use teff_provider::{
    CacheBoundary, CacheTtl, ChatCompletions, ChatRequest, Message, Part, Provider, ProviderEntry,
    ProviderSettings, Registry, StreamEvent, ToolSpec, WireFormat, collect,
};

fn entry(id: &str, base: &str, format: WireFormat) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.into(),
        ProviderSettings {
            base_url: Some(base.into()),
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

fn request(model: &str, ttl: CacheTtl) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        system: vec![Part::Text("stable instructions".into())],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            schema: json!({"type": "object"}),
        }],
        messages: vec![Message::user("history"), Message::user("latest")],
        cache: vec![
            CacheBoundary::AfterTools,
            CacheBoundary::AfterSystem,
            CacheBoundary::AfterMessage(0),
        ],
        cache_ttl: ttl,
        ..Default::default()
    }
}

fn reply(data: Value) -> Reply {
    Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: format!("data: {data}\n\n").into_bytes(),
        drop_after: None,
    }
}

#[tokio::test]
async fn messages_records_configured_stable_ttl_and_five_minute_history() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let server = Server::start(vec![Reply {
            body: b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec(),
            ..reply(json!({}))
        }]).await;
        let adapter = Messages::new(entry("anthropic", &server.base, WireFormat::Messages), None).unwrap();
        for ttl in [CacheTtl::OneHour, CacheTtl::FiveMinutes] {
            collect(adapter.stream(&request("claude-sonnet-4-6", ttl)).await.unwrap()).await.unwrap();
        }
        let sent = server.requests();
        assert_eq!(sent.len(), 2);
        for (sent, stable) in sent.iter().zip([json!({"type": "ephemeral", "ttl": "1h"}), json!({"type": "ephemeral"})]) {
            let body = sent.json();
            assert_eq!(body["tools"][0]["cache_control"], stable);
            assert_eq!(body["system"][0]["cache_control"], stable);
            assert_eq!(body["messages"][0]["content"][0]["cache_control"], json!({"type": "ephemeral"}));
            assert!(body["messages"][0]["content"][1].get("cache_control").is_none());
        }
    }).await.expect("recording requests timed out");
}

#[tokio::test]
async fn chat_records_configured_system_ttl_and_five_minute_history() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let server = Server::start(vec![reply(
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        )])
        .await;
        let adapter = ChatCompletions::new(
            entry("openrouter", &server.base, WireFormat::ChatCompletions),
            None,
        )
        .unwrap();
        for ttl in [CacheTtl::OneHour, CacheTtl::FiveMinutes] {
            collect(
                adapter
                    .stream(&request("anthropic/claude-sonnet-4.6", ttl))
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        }
        let sent = server.requests();
        assert_eq!(sent.len(), 2);
        for (sent, stable) in sent.iter().zip([
            json!({"type": "ephemeral", "ttl": "1h"}),
            json!({"type": "ephemeral"}),
        ]) {
            let body = sent.json();
            assert_eq!(body["messages"][0]["content"][0]["cache_control"], stable);
            assert_eq!(
                body["messages"][1]["content"][0]["cache_control"],
                json!({"type": "ephemeral"})
            );
            assert!(body["messages"][2]["content"].is_string());
        }
    })
    .await
    .expect("recording requests timed out");
}

#[tokio::test]
async fn responses_maps_optional_cache_writes_without_double_counting_input() {
    tokio::time::timeout(Duration::from_secs(5), async {
        for (details, input, written) in [
            (json!({"cached_tokens": 300, "cache_write_tokens": 200}), 500, 200),
            (json!({"cached_tokens": 300}), 700, 0),
            (json!({"cached_tokens": 300, "cache_write_tokens": 0}), 700, 0),
            (json!({"cached_tokens": 300, "cache_write_tokens": null}), 700, 0),
            (json!({"cached_tokens": 300, "cache_write_tokens": 900}), 0, 900),
        ] {
            let completed = json!({"type": "response.completed", "response": {
                "status": "completed", "model": "model", "usage": {
                    "input_tokens": 1000, "input_tokens_details": details,
                    "output_tokens": 30, "output_tokens_details": {"reasoning_tokens": 10}, "cost": 0.5
                }
            }});
            let events: Vec<_> = responses::events(stream::iter([Ok(completed.to_string())])).collect().await;
            let usage = events.into_iter().find_map(|event| match event.unwrap() {
                StreamEvent::Usage(usage) => Some(usage),
                _ => None,
            }).expect("usage event");
            assert_eq!((usage.input, usage.cache_read, usage.cache_write), (input, 300, written));
            assert_eq!((usage.output, usage.reasoning, usage.cost_usd), (30, 10, Some(0.5)));
        }
    }).await.expect("usage parsing timed out");
}
