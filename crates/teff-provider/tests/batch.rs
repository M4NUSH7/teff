mod support;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use support::{Reply, Server};
use teff_provider::batch::{BatchClient, BatchError, BatchHandle, BatchRequest, BatchState, Shape};
use teff_provider::batch::{parse_support, support_for};
use teff_provider::wire::messages::ANTHROPIC_VERSION;
use teff_provider::{CacheTtl, Capabilities, ChatRequest, Message, ModelEntry, ProviderEntry};
use teff_provider::{ProviderError, Secret, ToolChoice, WireFormat};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/batch/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn entries(shape: Shape, base: &str) -> (ProviderEntry, ModelEntry) {
    let config: Value = serde_json::from_str(&fixture("providers.json")).unwrap();
    let row = &config[match shape {
        Shape::ChatCompletionsFile => "chat",
        Shape::MessagesBatch => "messages",
    }];
    let format = match shape {
        Shape::ChatCompletionsFile => WireFormat::ChatCompletions,
        Shape::MessagesBatch => WireFormat::Messages,
    };
    let model = ModelEntry {
        id: row["model"].as_str().unwrap().into(),
        format,
        base_url: Some(base.into()),
        context: 10000,
        max_output: 1000,
        price: None,
        caps: Capabilities::default(),
    };
    let entry = ProviderEntry {
        id: row["id"].as_str().unwrap().into(),
        name: "batch test".into(),
        base_url: "http://127.0.0.1:1/wrong".into(),
        key_env: Vec::new(),
        format,
        local: false,
        headers: BTreeMap::from([("x-configured".into(), "present".into())]),
        models: vec![model.clone()],
    };
    (entry, model)
}

fn client(shape: Shape, base: &str) -> BatchClient {
    let (entry, model) = entries(shape, base);
    BatchClient::new(entry, Some(Secret::new("test-key-secret")), &model).unwrap()
}

fn requests(shape: Shape, ids: &[&str]) -> Vec<BatchRequest> {
    let (_, model) = entries(shape, "http://127.0.0.1/v1");
    ids.iter()
        .map(|id| BatchRequest {
            custom_id: (*id).into(),
            request: ChatRequest {
                model: model.id.clone(),
                system: Vec::new(),
                messages: vec![Message::user(*id)],
                tools: Vec::new(),
                tool_choice: ToolChoice::Auto,
                cache: Vec::new(),
                max_output: Some(64),
                effort: None,
                parallel_tools: None,
                session: None,
                cache_ttl: CacheTtl::FiveMinutes,
            },
        })
        .collect()
}

fn handle(shape: Shape) -> BatchHandle {
    BatchHandle {
        remote_id: "batch-id".into(),
        shape,
        count: 1,
    }
}

fn assert_headers(request: &support::Recorded, shape: Shape) {
    assert_eq!(request.header("x-configured"), Some("present"));
    match shape {
        Shape::ChatCompletionsFile => assert_eq!(
            request.header("authorization"),
            Some("Bearer test-key-secret")
        ),
        Shape::MessagesBatch => {
            assert_eq!(request.header("x-api-key"), Some("test-key-secret"));
            assert_eq!(request.header("anthropic-version"), Some(ANTHROPIC_VERSION));
        }
    }
}

#[test]
fn support_is_validated_and_loaded_from_data() {
    let text = include_str!("../catalogue/batch.json");
    let rows = parse_support(text).unwrap();
    let config: Value = serde_json::from_str(&fixture("providers.json")).unwrap();
    for (key, shape) in [
        ("chat", Shape::ChatCompletionsFile),
        ("messages", Shape::MessagesBatch),
    ] {
        let id = config[key]["id"].as_str().unwrap();
        assert_eq!(support_for(id).unwrap().shape, shape);
        assert_eq!(support_for(id).unwrap(), rows[id]);
    }
    assert!(support_for(config["unsupported"].as_str().unwrap()).is_none());
    for (field, bad) in [
        ("version", json!(2)),
        ("shape", json!("unknown")),
        ("discount", json!(1.0)),
        ("discount", json!(-0.1)),
        ("window_hours", json!(0)),
        ("max_requests", json!(0)),
    ] {
        let mut data: Value = serde_json::from_str(text).unwrap();
        if field == "version" {
            data[field] = bad;
        } else {
            data["providers"]
                .as_object_mut()
                .unwrap()
                .values_mut()
                .next()
                .unwrap()[field] = bad;
        }
        assert!(parse_support(&data.to_string()).is_err(), "{field}");
    }
}

#[tokio::test]
async fn chat_submit_uses_multipart_model_base_and_adapter_token_parameter() {
    let server = Server::start(vec![
        Reply::status(200, r#"{"id":"input-file"}"#),
        Reply::status(200, r#"{"id":"batch-id"}"#),
    ])
    .await;
    let base = format!("{}/nested/", server.base);
    let client = client(Shape::ChatCompletionsFile, &base);
    let h = client
        .submit(&requests(Shape::ChatCompletionsFile, &["first", "second"]))
        .await
        .unwrap();
    assert_eq!(
        h,
        BatchHandle {
            remote_id: "batch-id".into(),
            shape: Shape::ChatCompletionsFile,
            count: 2
        }
    );
    let recorded = server.requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].path, "/v1/nested/files");
    let content_type = recorded[0].header("content-type").unwrap();
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    assert!(recorded[0].body.starts_with(&format!("--{boundary}\r\n")));
    assert!(recorded[0].body.ends_with(&format!("--{boundary}--\r\n")));
    assert!(
        recorded[0]
            .body
            .contains("name=\"purpose\"\r\n\r\nbatch\r\n")
    );
    assert!(
        recorded[0]
            .body
            .contains("name=\"file\"; filename=\"batch.jsonl\"")
    );
    let lines: Vec<Value> = recorded[0]
        .body
        .lines()
        .filter(|s| s.starts_with('{'))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    for (line, id) in lines.iter().zip(["first", "second"]) {
        assert_eq!(line["custom_id"], id);
        assert_eq!(line["method"], "POST");
        assert_eq!(line["url"], "/v1/nested/chat/completions");
        assert!(line["body"].get("stream").is_none());
        assert!(line["body"].get("stream_options").is_none());
        assert!(line["body"].get("max_tokens").is_none());
        assert_eq!(line["body"]["max_completion_tokens"], 64);
    }
    assert_eq!(
        lines[0]["body"],
        serde_json::from_str::<Value>(&fixture("chat-body.json")).unwrap()
    );
    assert_eq!(recorded[1].path, "/v1/nested/batches");
    assert_eq!(
        recorded[1].json(),
        json!({"input_file_id":"input-file", "endpoint":"/v1/nested/chat/completions", "completion_window":"24h"})
    );
    for r in &recorded {
        assert_headers(r, Shape::ChatCompletionsFile);
    }
}

#[tokio::test]
async fn chat_poll_maps_all_statuses_and_counts() {
    let statuses = [
        "validating",
        "in_progress",
        "finalizing",
        "cancelling",
        "completed",
        "failed",
        "expired",
        "cancelled",
    ];
    let replies = statuses
        .iter()
        .map(|status| {
            Reply::status(
                200,
                &json!({
                    "status": status, "request_counts": {"completed": 2,"failed": 1,"total": 5},
                    "errors": {"data": [{"message": "failed test-key-secret"}]}, "future": true,
                })
                .to_string(),
            )
        })
        .collect();
    let server = Server::start(replies).await;
    let client = client(Shape::ChatCompletionsFile, &server.base);
    let expected = [
        BatchState::InProgress { done: 3, total: 5 },
        BatchState::InProgress { done: 3, total: 5 },
        BatchState::InProgress { done: 3, total: 5 },
        BatchState::InProgress { done: 3, total: 5 },
        BatchState::Ended,
        BatchState::Failed("failed [redacted]".into()),
        BatchState::Expired,
        BatchState::Cancelled,
    ];
    for state in expected {
        assert_eq!(
            client
                .poll(&handle(Shape::ChatCompletionsFile))
                .await
                .unwrap(),
            state
        );
    }
    for r in server.requests() {
        assert_eq!(r.method, "GET");
        assert_eq!(r.path, "/v1/batches/batch-id");
        assert_headers(&r, Shape::ChatCompletionsFile);
    }
}

#[tokio::test]
async fn chat_fetch_orders_results_normalizes_usage_and_fills_missing_ids() {
    let server = Server::start(vec![
        Reply::status(200, r#"{"id":"input-file"}"#),
        Reply::status(200, r#"{"id":"batch-id"}"#),
        Reply::status(
            200,
            r#"{"output_file_id":"output","error_file_id":"errors"}"#,
        ),
        Reply::status(200, &fixture("chat-output.jsonl")),
        Reply::status(200, &fixture("chat-errors.jsonl")),
    ])
    .await;
    let client = client(Shape::ChatCompletionsFile, &server.base);
    let ids = ["first", "second", "bad", "third", "missing"];
    let h = client
        .submit(&requests(Shape::ChatCompletionsFile, &ids))
        .await
        .unwrap();
    let results = client.fetch(&h).await.unwrap();
    assert_eq!(
        results
            .iter()
            .map(|r| r.custom_id.as_str())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(results.iter().filter(|r| r.outcome.is_ok()).count(), 3);
    let first = results[0].outcome.as_ref().unwrap();
    assert_eq!(first.text, "one");
    assert_eq!(first.model_served.as_deref(), Some("served"));
    assert_eq!(
        (
            first.usage.input,
            first.usage.cache_read,
            first.usage.output,
            first.usage.reasoning
        ),
        (60, 40, 20, 7)
    );
    assert_eq!(
        results[2].outcome.as_ref().unwrap_err(),
        "invalid [redacted]"
    );
    assert_eq!(
        results[4].outcome.as_ref().unwrap_err(),
        "no result returned"
    );
    let recorded = server.requests();
    assert_eq!(recorded[3].path, "/v1/files/output/content");
    assert_eq!(recorded[4].path, "/v1/files/errors/content");
    for r in &recorded {
        assert_headers(r, Shape::ChatCompletionsFile);
    }
}

#[tokio::test]
async fn messages_submit_poll_and_fetch_reuse_adapter_body_and_headers() {
    let server = Server::start(vec![
        Reply::status(200, r#"{"id":"batch-id"}"#),
        Reply::status(200, r#"{"processing_status":"in_progress","request_counts":{"processing":1,"succeeded":2,"errored":3,"canceled":4,"expired":5}}"#),
        Reply::status(200, r#"{"processing_status":"canceling","request_counts":{"processing":1,"succeeded":2,"errored":3,"canceled":4,"expired":5}}"#),
        Reply::status(200, r#"{"processing_status":"ended"}"#),
        Reply::status(200, &fixture("messages-output.jsonl")),
    ]).await;
    let client = client(Shape::MessagesBatch, &server.base);
    let h = client
        .submit(&requests(
            Shape::MessagesBatch,
            &["first", "second", "third", "fourth", "missing"],
        ))
        .await
        .unwrap();
    assert_eq!(h.remote_id, "batch-id");
    for _ in 0..2 {
        assert_eq!(
            client.poll(&h).await.unwrap(),
            BatchState::InProgress {
                done: 14,
                total: 15
            }
        );
    }
    assert_eq!(client.poll(&h).await.unwrap(), BatchState::Ended);
    let results = client.fetch(&h).await.unwrap();
    assert_eq!(results.len(), 5);
    let reply = results[0].outcome.as_ref().unwrap();
    assert_eq!(reply.text, "one two");
    assert_eq!(reply.model_served.as_deref(), Some("served"));
    assert_eq!(
        (
            reply.usage.input,
            reply.usage.output,
            reply.usage.cache_read,
            reply.usage.cache_write
        ),
        (10, 5, 20, 30)
    );
    assert_eq!(
        results[1].outcome.as_ref().unwrap_err(),
        "errored: invalid [redacted]"
    );
    assert_eq!(results[2].outcome.as_ref().unwrap_err(), "expired");
    assert_eq!(results[3].outcome.as_ref().unwrap_err(), "canceled");
    assert_eq!(
        results[4].outcome.as_ref().unwrap_err(),
        "no result returned"
    );
    let recorded = server.requests();
    assert_eq!(recorded[0].path, "/v1/messages/batches");
    assert_eq!(
        recorded[0].json()["requests"][0],
        json!({"custom_id":"first", "params":serde_json::from_str::<Value>(&fixture("messages-body.json")).unwrap()})
    );
    for item in recorded[0].json()["requests"].as_array().unwrap() {
        assert!(item["params"].get("stream").is_none());
    }
    assert_eq!(recorded[4].path, "/v1/messages/batches/batch-id/results");
    for r in &recorded {
        assert_headers(r, Shape::MessagesBatch);
    }
}

#[tokio::test]
async fn limits_empty_and_unsupported_fail_before_network() {
    let c = client(Shape::ChatCompletionsFile, "http://127.0.0.1:1/v1");
    assert!(matches!(c.submit(&[]).await, Err(BatchError::Decode(s)) if s == "no requests"));
    let mut reqs = requests(Shape::ChatCompletionsFile, &["first"]);
    reqs.resize(c.support().max_requests as usize + 1, reqs[0].clone());
    assert!(
        matches!(c.submit(&reqs).await, Err(BatchError::TooMany {limit}) if limit == c.support().max_requests)
    );
    let (mut entry, model) = entries(Shape::ChatCompletionsFile, "http://127.0.0.1:1");
    let config: Value = serde_json::from_str(&fixture("providers.json")).unwrap();
    entry.id = config["unsupported"].as_str().unwrap().into();
    assert!(matches!(
        BatchClient::new(entry, None, &model),
        Err(BatchError::Unsupported)
    ));
}

#[tokio::test]
async fn cancellation_accepts_already_finished_for_both_shapes() {
    for shape in [Shape::ChatCompletionsFile, Shape::MessagesBatch] {
        let server = Server::start(vec![
            Reply::status(200, "{}"),
            Reply::status(400, r#"{"error":{"message":"batch is already finished"}}"#),
            Reply::status(
                409,
                r#"{"error":{"message":"cannot cancel a completed batch"}}"#,
            ),
            Reply::status(
                400,
                r#"{"error":{"message":"invalid batch test-key-secret"}}"#,
            ),
        ])
        .await;
        let c = client(shape, &server.base);
        for _ in 0..3 {
            c.cancel(&handle(shape)).await.unwrap();
        }
        let error = c.cancel(&handle(shape)).await.unwrap_err();
        assert!(matches!(
            error,
            BatchError::Provider(ProviderError::BadRequest { .. })
        ));
        assert!(!format!("{error:?}").contains("test-key-secret"));
        for r in server.requests() {
            assert_eq!(r.method, "POST");
            assert_eq!(
                r.path,
                match shape {
                    Shape::ChatCompletionsFile => "/v1/batches/batch-id/cancel",
                    Shape::MessagesBatch => "/v1/messages/batches/batch-id/cancel",
                }
            );
            assert_headers(&r, shape);
        }
    }
}

#[tokio::test]
async fn provider_failures_and_malformed_results_are_errors_with_redacted_keys() {
    for shape in [Shape::ChatCompletionsFile, Shape::MessagesBatch] {
        for status in [401, 429] {
            let server = Server::start(vec![Reply::status(
                status,
                r#"{"error":{"message":"test-key-secret"}}"#,
            )])
            .await;
            let error = client(shape, &server.base)
                .poll(&handle(shape))
                .await
                .unwrap_err();
            match (status, &error) {
                (401, BatchError::Provider(ProviderError::Auth)) => {}
                (429, BatchError::Provider(ProviderError::RateLimited { .. })) => {}
                _ => panic!("wrong error {error:?}"),
            }
            assert!(!format!("{error:?} {error}").contains("test-key-secret"));
        }
        let replies = match shape {
            Shape::ChatCompletionsFile => vec![
                Reply::status(200, r#"{"output_file_id":"output"}"#),
                Reply::status(200, "not json"),
            ],
            Shape::MessagesBatch => vec![Reply::status(200, "not json")],
        };
        let server = Server::start(replies).await;
        assert!(matches!(
            client(shape, &server.base).fetch(&handle(shape)).await,
            Err(BatchError::Decode(_))
        ));
    }
}

#[tokio::test]
async fn a_create_that_gets_a_5xx_is_sent_once_and_returns_the_error() {
    for shape in [Shape::ChatCompletionsFile, Shape::MessagesBatch] {
        let server = Server::start(vec![
            Reply::status(503, "unavailable"),
            Reply::status(200, r#"{"id":"batch-id","file_id":"file-id"}"#),
        ])
        .await;
        let error = client(shape, &server.base)
            .submit(&requests(shape, &["a"]))
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            BatchError::Provider(ProviderError::Server { status: 503 })
        ));
        assert_eq!(server.requests().len(), 1);
        assert_eq!(server.requests()[0].method, "POST");
    }
}

#[tokio::test]
async fn a_poll_that_gets_a_5xx_is_still_retried() {
    let shape = Shape::MessagesBatch;
    let server = Server::start(vec![
        Reply::status(503, "unavailable"),
        Reply::status(200, r#"{"processing_status":"ended"}"#),
    ])
    .await;
    assert_eq!(
        client(shape, &server.base)
            .poll(&handle(shape))
            .await
            .unwrap(),
        BatchState::Ended
    );
    assert_eq!(server.requests().len(), 2);
}
