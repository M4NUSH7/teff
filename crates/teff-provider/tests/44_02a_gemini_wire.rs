mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::Catalogue;
use teff_provider::gemini_decision::*;
use teff_provider::{ProviderEntry, Registry, Secret};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

const KEY: &str = "gem-fixture-key-123";
const REQUEST_MIXED: &str = include_str!("fixtures/gemini_decision/request_mixed.json");
const REPLY_MIXED: &str = include_str!("fixtures/gemini_decision/reply_mixed.json");
const REPLY_PARTIAL: &str = include_str!("fixtures/gemini_decision/reply_partial.json");
const REPLY_SCORE_OBJECT: &str = include_str!("fixtures/gemini_decision/reply_score_object.json");
const ERROR_400_LIMIT: &str = include_str!("fixtures/gemini_decision/error_400_limit.json");
const ERROR_400_BLOCKED: &str = include_str!("fixtures/gemini_decision/error_400_blocked.json");
const ERROR_401: &str = include_str!("fixtures/gemini_decision/error_401.json");
const ERROR_429_HEADER: &str = include_str!("fixtures/gemini_decision/error_429_header.json");
const ERROR_429_DETAIL: &str = include_str!("fixtures/gemini_decision/error_429_detail.json");
const ERROR_503: &str = include_str!("fixtures/gemini_decision/error_503.json");

fn entry(base: &str) -> ProviderEntry {
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"gemini","local":true,"models":[]
    }]}))
    .unwrap();
    Registry::from_catalogue(&catalogue, &BTreeMap::new())
        .unwrap()
        .provider("fixture")
        .unwrap()
        .clone()
}

fn s(text: &str) -> String {
    text.to_string()
}

fn mixed_request() -> GeminiRequest {
    GeminiRequest {
        model: s("gemini-decision-1"),
        input: vec![s("Card: the change is small."), s("Context: project fixture")],
        questions: vec![
            (
                s("r0q0"),
                GeminiQuestion::Noul {
                    instructions: s("Is it safe?"),
                    true_description: s("safe"),
                    false_description: s("unsafe"),
                },
            ),
            (
                s("r0q1"),
                GeminiQuestion::Choice {
                    instructions: s("Choose the colour."),
                    options: vec![(s("o000"), s("red")), (s("o001"), s("green")), (s("o002"), s("blue"))],
                },
            ),
            (
                s("r0q2"),
                GeminiQuestion::Score {
                    instructions: s("Rate the change."),
                    levels: vec![s("low"), s("medium"), s("high")],
                },
            ),
        ],
    }
}

fn score_request(levels: usize) -> GeminiRequest {
    GeminiRequest {
        model: s("gemini-decision-1"),
        input: vec![s("Card: one")],
        questions: vec![(
            s("r0q0"),
            GeminiQuestion::Score {
                instructions: s("Rate it."),
                levels: (0..levels).map(|i| format!("level {i}")).collect(),
            },
        )],
    }
}

fn noul(key: &str) -> (String, GeminiQuestion) {
    (
        s(key),
        GeminiQuestion::Noul { instructions: s("Is it safe?"), true_description: s("safe"), false_description: s("unsafe") },
    )
}

async fn decide(reply: Reply, req: &GeminiRequest) -> (Result<GeminiReply, GeminiError>, Server) {
    let server = Server::start(vec![reply]).await;
    let client = GeminiClient::new().unwrap();
    let result = client
        .decide(&entry(&server.base), Some(&Secret::new(KEY)), req, Duration::from_secs(5))
        .await;
    (result, server)
}

#[tokio::test]
async fn request_serialises_the_three_types() {
    let (result, server) = decide(Reply::status(200, REPLY_MIXED), &mixed_request()).await;
    result.unwrap();
    let received = server.requests();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].method, "POST");
    assert_eq!(received[0].path, "/v1/decisions");
    assert_eq!(received[0].body, REQUEST_MIXED.trim());
    assert_eq!(endpoint("https://generativelanguage.googleapis.com/v1beta"), "https://generativelanguage.googleapis.com/v1beta/decisions");
}

#[tokio::test]
async fn reply_decodes_noul_choice_and_score() {
    let (result, _server) = decide(Reply::status(200, REPLY_MIXED), &mixed_request()).await;
    let reply = result.unwrap();
    assert_eq!(reply.input_tokens, Some(1234));
    assert_eq!(reply.answers["r0q0"], GeminiAnswer::Noul(0.83));
    assert_eq!(
        reply.answers["r0q1"],
        GeminiAnswer::Choice(BTreeMap::from([(s("o000"), 0.1), (s("o001"), 0.1), (s("o002"), 0.8)]))
    );
    assert_eq!(reply.answers["r0q2"], GeminiAnswer::Score(vec![0.05, 0.85, 0.1]));

    // An integer-keyed object is read in numeric order: "10" comes after "9", not after "1".
    let (result, _server) = decide(Reply::status(200, REPLY_SCORE_OBJECT), &score_request(11)).await;
    let reply = result.unwrap();
    assert_eq!(reply.input_tokens, Some(50));
    let mut expected = vec![0.0f32; 9];
    expected.extend([0.4, 0.6]);
    assert_eq!(reply.answers["r0q0"], GeminiAnswer::Score(expected));
}

#[tokio::test]
async fn bad_answer_is_absent_not_fatal() {
    let (result, _server) = decide(Reply::status(200, REPLY_PARTIAL), &mixed_request()).await;
    let reply = result.unwrap();
    assert!(!reply.answers.contains_key("r0q1"), "a choice answer that misses an option is absent");
    assert_eq!(reply.answers["r0q0"], GeminiAnswer::Noul(0.83));
    assert_eq!(reply.answers["r0q2"], GeminiAnswer::Score(vec![0.05, 0.85, 0.1]));
}

#[test]
fn validate_refuses_bad_keys_counts_and_positional_option() {
    mixed_request().validate().unwrap();
    let with = |questions: Vec<(String, GeminiQuestion)>| GeminiRequest { model: s("gemini-decision-1"), input: vec![s("Card")], questions };
    assert_eq!(with(vec![noul("bad key")]).validate(), Err(GeminiError::BadRequest));
    assert_eq!(with(vec![noul("q:1")]).validate(), Err(GeminiError::BadRequest));
    assert_eq!(with(vec![noul("q1"), noul("q1")]).validate(), Err(GeminiError::BadRequest));
    assert_eq!(with(vec![]).validate(), Err(GeminiError::BadRequest));
    let many: Vec<_> = (0..1001).map(|i| noul(&format!("q{i}"))).collect();
    assert_eq!(with(many).validate(), Err(GeminiError::BadRequest));
    let thousand: Vec<_> = (0..1000).map(|i| noul(&format!("q{i}"))).collect();
    assert_eq!(with(thousand).validate(), Ok(()));
    let positional = GeminiQuestion::Choice {
        instructions: s("Pick."),
        options: vec![(s("o000"), s("red")), (s("none_of_the_above"), s("neither"))],
    };
    assert_eq!(with(vec![(s("q1"), positional)]).validate(), Err(GeminiError::BadRequest));
}

#[tokio::test]
async fn status_codes_map_to_errors() {
    let req = mixed_request();
    let (result, _server) = decide(Reply::status(401, ERROR_401), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::Auth);
    let (result, server) = decide(Reply::status(503, ERROR_503), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::Server { status: 503 });
    assert_eq!(server.requests().len(), 1, "a call makes exactly one request");
    let (result, _server) = decide(Reply::status(400, ERROR_400_LIMIT), &req).await;
    assert!(matches!(result.unwrap_err(), GeminiError::LimitExceeded { .. }));
    let (result, _server) = decide(Reply::status(400, ERROR_400_BLOCKED), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::Blocked { code: s("safety") });
    let (result, _server) = decide(Reply::status(200, "ok"), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::Malformed);
}

#[tokio::test]
async fn retry_after_reads_header_and_detail() {
    let req = mixed_request();
    let (result, _server) = decide(Reply::status(429, ERROR_429_HEADER).header("retry-after", "3"), &req).await;
    let GeminiError::RateLimited { retry_after: Some(wait) } = result.unwrap_err() else {
        panic!("a 429 with a retry-after header carries the delay")
    };
    assert!(wait > Duration::from_secs(1) && wait <= Duration::from_secs(3), "{wait:?}");
    let (result, _server) = decide(Reply::status(429, ERROR_429_DETAIL), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::RateLimited { retry_after: Some(Duration::from_millis(1500)) });
    // Both present: the later one wins.
    let (result, _server) = decide(Reply::status(429, ERROR_429_DETAIL).header("retry-after", "1"), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::RateLimited { retry_after: Some(Duration::from_millis(1500)) });
    let (result, _server) = decide(Reply::status(429, ERROR_429_HEADER), &req).await;
    assert_eq!(result.unwrap_err(), GeminiError::RateLimited { retry_after: None });
}

#[tokio::test]
async fn key_header_is_sent_and_never_printed() {
    let req = mixed_request();
    let (result, server) = decide(Reply::status(200, REPLY_MIXED), &req).await;
    result.unwrap();
    assert_eq!(server.requests()[0].header("x-goog-api-key"), Some(KEY));
    // A body that echoes the key must not carry it into the error.
    let echo = format!(r#"{{"error":{{"code":"invalid_argument","message":"Too many items for key {KEY}: the maximum is 1000"}}}}"#);
    let replies = [
        Reply::status(401, ERROR_401),
        Reply::status(503, ERROR_503),
        Reply::status(400, ERROR_400_LIMIT),
        Reply::status(400, ERROR_400_BLOCKED),
        Reply::status(429, ERROR_429_DETAIL),
        Reply::status(400, &echo),
        Reply::status(200, "ok"),
    ];
    for reply in replies {
        let (result, _server) = decide(reply, &req).await;
        let shown = format!("{:?}", result.unwrap_err());
        assert!(!shown.contains(KEY), "{shown}");
    }
    assert!(!format!("{req:?}").contains(KEY));
}

#[tokio::test]
async fn client_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = [0u8; 8192];
        let _ = socket.read(&mut bytes).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let client = GeminiClient::new().unwrap();
    let result = client
        .decide(&entry(&base), Some(&Secret::new(KEY)), &mixed_request(), Duration::from_millis(150))
        .await;
    assert_eq!(result.unwrap_err(), GeminiError::Timeout);
}

#[test]
fn cost_is_input_only() {
    assert!((cost_usd(1_000_000) - 0.10).abs() < 1e-12);
    assert_eq!(cost_usd(0), 0.0);
}
