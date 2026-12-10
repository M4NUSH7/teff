mod support;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use futures_util::StreamExt;
use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::wire::responses::Responses;
use teff_provider::{
    ChatCompletions, ChatRequest, Message, Provider, ProviderError, ProviderSettings, Registry,
    WireFormat,
};
use tokio::time::timeout;

async fn keeps_retry_after(format: WireFormat) {
    let error = r#"{"error":{"code":429,"message":"rate limited"}}"#;
    let mut replies = vec![
        Reply::status(429, error).header("retry-after", "7"),
        Reply {
            status: 200,
            headers: vec![
                ("content-type".into(), "text/event-stream".into()),
                ("retry-after".into(), "7".into()),
            ],
            body: format!("data: {error}\n\n").into_bytes(),
            drop_after: None,
        },
    ];
    if format == WireFormat::Responses {
        replies.push(Reply {
            body: b"data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\"}\n\n".to_vec(),
            ..replies[1].clone()
        });
    }
    for reply in replies {
        let server = Server::start(vec![reply]).await;
        let id = match format {
            WireFormat::ChatCompletions => "reset-chat",
            WireFormat::Responses => "reset-responses",
            _ => unreachable!(),
        };
        let settings = BTreeMap::from([(
            id.to_string(),
            ProviderSettings {
                base_url: Some(server.base.clone()),
                format: Some(format),
                ..Default::default()
            },
        )]);
        let registry = Registry::from_catalogue(embedded(), &settings).unwrap();
        let entry = registry.provider(id).unwrap().clone();
        let provider: Box<dyn Provider> = match format {
            WireFormat::ChatCompletions => Box::new(ChatCompletions::new(entry, None).unwrap()),
            WireFormat::Responses => Box::new(Responses::new(entry, None).unwrap()),
            _ => unreachable!(),
        };
        let request = ChatRequest {
            model: "test-model".into(),
            messages: vec![Message::user("hello")],
            ..Default::default()
        };
        let before = SystemTime::now();
        let error = match provider.stream(&request).await {
            Err(error) => error,
            Ok(mut stream) => stream
                .next()
                .await
                .expect("stream yields an error")
                .unwrap_err(),
        };
        let after = SystemTime::now();
        let ProviderError::RateLimited { reset: Some(reset) } = error else {
            panic!("expected rate limit with a reset, got {error:?}");
        };
        assert!(reset >= before + Duration::from_secs(7));
        assert!(reset <= after + Duration::from_secs(7));
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_chat_429_keeps_retry_after() {
    timeout(
        Duration::from_secs(5),
        keeps_retry_after(WireFormat::ChatCompletions),
    )
    .await
    .expect("chat reset check finishes within the timeout");
}

#[tokio::test]
async fn a_responses_429_keeps_retry_after() {
    timeout(
        Duration::from_secs(5),
        keeps_retry_after(WireFormat::Responses),
    )
    .await
    .expect("responses reset check finishes within the timeout");
}
