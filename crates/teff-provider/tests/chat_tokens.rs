mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::http::RetryPolicy;
use teff_provider::{
    ChatCompletions, ChatRequest, Message, Provider, ProviderEntry, ProviderError, ProviderSettings,
    Registry, Secret, StreamEvent, WireFormat,
};

const FAST: RetryPolicy = RetryPolicy {
    retries: 2,
    backoff: Duration::from_millis(1),
};
const USE_COMPLETION: &str =
    "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.";
const USE_TOKENS: &str = "Unsupported parameter: 'max_completion_tokens'";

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
        max_output: Some(123),
        ..Default::default()
    }
}

fn bad_request(message: &str) -> Reply {
    Reply::status(400, &json!({"error": {"message": message}}).to_string())
}

fn assert_limit(body: &Value, field: &str) {
    assert_eq!(body[field], 123);
    let other = if field == "max_tokens" {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    assert!(body.get(other).is_none(), "{body}");
}

async fn assert_text(provider: &ChatCompletions, req: &ChatRequest) {
    let events: Vec<_> = provider
        .stream(req)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;
    assert!(events.iter().any(|event| matches!(event, StreamEvent::TextDelta(text) if text == "Hello")));
    assert!(events.iter().any(|event| matches!(event, StreamEvent::Done { .. })));
}

#[tokio::test]
async fn openai_family_models_send_max_completion_tokens() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let provider = adapter("deepseek", &server, None);
    for model in ["o3-mini", "openai/gpt-5-mini", "o1-mini", "vendor/O4-mini"] {
        let body = serde_json::from_str(&provider.body(&request(model)).unwrap()).unwrap();
        assert_limit(&body, "max_completion_tokens");
    }
    let mut direct = entry("deepseek", &server);
    direct.base_url = "https://api.openai.com/v1".into();
    let provider = ChatCompletions::new(direct, None).unwrap();
    let body = serde_json::from_str(&provider.body(&request("gpt-4.1")).unwrap()).unwrap();
    assert_limit(&body, "max_completion_tokens");
}

#[tokio::test]
async fn other_models_keep_max_tokens() {
    let server = Server::start(vec![Reply::sse("text.sse")]).await;
    let provider = adapter("deepseek", &server, None);
    for model in ["deepseek-flash", "gpt-4.1", "gpt-5-vendor/other-model"] {
        let body = serde_json::from_str(&provider.body(&request(model)).unwrap()).unwrap();
        assert_limit(&body, "max_tokens");
    }
}

#[tokio::test]
async fn unsupported_max_tokens_error_retries_once_with_max_completion_tokens() {
    for message in [USE_COMPLETION, "max_completion_tokens: not supported", "Use MAX_COMPLETION_TOKENS"] {
        let server = Server::start(vec![bad_request(message), Reply::sse("text.sse")]).await;
        let provider = adapter("deepseek", &server, None);
        assert_text(&provider, &request("unknown-model")).await;
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_limit(&requests[0].json(), "max_tokens");
        assert_limit(&requests[1].json(), "max_completion_tokens");
    }
}

#[tokio::test]
async fn learned_parameter_is_used_on_the_next_request() {
    let server = Server::start(vec![bad_request(USE_COMPLETION), Reply::sse("text.sse")]).await;
    let provider = adapter("deepseek", &server, None);
    let req = request("unknown-model");
    assert_text(&provider, &req).await;
    assert_text(&provider, &req).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_limit(&requests[0].json(), "max_tokens");
    assert_limit(&requests[1].json(), "max_completion_tokens");
    assert_limit(&requests[2].json(), "max_completion_tokens");
    let body = serde_json::from_str(&provider.body(&req).unwrap()).unwrap();
    assert_limit(&body, "max_completion_tokens");
    let body = serde_json::from_str(&provider.body(&request("other-model")).unwrap()).unwrap();
    assert_limit(&body, "max_tokens");
    let fresh = adapter("deepseek", &server, None);
    let body = serde_json::from_str(&fresh.body(&req).unwrap()).unwrap();
    assert_limit(&body, "max_tokens");
}

#[tokio::test]
async fn unsupported_max_completion_tokens_retries_back_once() {
    for message in [USE_TOKENS, "Unrecognized max_completion_tokens", "Unknown parameter: max_completion_tokens"] {
        let server = Server::start(vec![bad_request(message), Reply::sse("text.sse")]).await;
        let provider = adapter("deepseek", &server, None);
        let req = request("o3-mini");
        assert_text(&provider, &req).await;
        let requests = server.requests();
        assert_eq!(requests.len(), 2);
        assert_limit(&requests[0].json(), "max_completion_tokens");
        assert_limit(&requests[1].json(), "max_tokens");
        let body = serde_json::from_str(&provider.body(&req).unwrap()).unwrap();
        assert_limit(&body, "max_tokens");
    }
}

#[tokio::test]
async fn a_second_bad_request_is_not_retried_again() {
    let server = Server::start(vec![bad_request(USE_COMPLETION), bad_request(USE_TOKENS)]).await;
    let provider = adapter("deepseek", &server, None);
    let error = provider.stream(&request("unknown-model")).await.err().unwrap();
    assert_eq!(error, ProviderError::BadRequest { message: USE_TOKENS.into() });
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_limit(&requests[0].json(), "max_tokens");
    assert_limit(&requests[1].json(), "max_completion_tokens");
}

#[tokio::test]
async fn unrelated_bad_request_is_not_retried() {
    for (model, message) in [
        ("unknown-model", "Unsupported parameter: temperature"),
        ("unknown-model", "max_completion_tokens exceeds the limit"),
        ("o3-mini", "Use max_completion_tokens"),
    ] {
        let server = Server::start(vec![bad_request(message)]).await;
        let provider = adapter("deepseek", &server, None);
        let error = provider.stream(&request(model)).await.err().unwrap();
        assert_eq!(error, ProviderError::BadRequest { message: message.into() });
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn requests_without_an_output_limit_never_retry() {
    for (model, message) in [("unknown-model", USE_COMPLETION), ("o3-mini", USE_TOKENS)] {
        let server = Server::start(vec![bad_request(message)]).await;
        let provider = adapter("deepseek", &server, None);
        let mut req = request(model);
        req.max_output = None;
        let error = provider.stream(&req).await.err().unwrap();
        assert_eq!(error, ProviderError::BadRequest { message: message.into() });
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body = requests[0].json();
        assert!(body.get("max_tokens").is_none());
        assert!(body.get("max_completion_tokens").is_none());
    }
}
