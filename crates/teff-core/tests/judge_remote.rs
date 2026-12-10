#[path = "../../teff-provider/tests/support/mod.rs"]
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::judge_remote::{RemoteJudge, build_request};
use teff_gate::ask::{AnswerSink, Asker, Use};
use teff_gate::judge::{
    Judge, JudgeContext, JudgeError, JudgeMode, JudgeReply, JudgeRequest, Tier,
};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_provider::Secret;
use teff_provider::catalogue::Catalogue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const RESPONSE: &str = include_str!("../../teff-provider/tests/fixtures/decisions/response.json");
const REQUEST: &str = include_str!("../../teff-provider/tests/fixtures/decisions/request.json");

fn settings(models: &[&str], timeout: u64) -> Settings {
    let mut config = Config::default();
    config.local.judge_timeout_ms = timeout;
    config.local.judge_cooldown_s = 60;
    config.local.judge_remote_ok = true;
    // The yes/no band the golden answers were written for; the default band is tested below.
    config.local.judge_unsure_low = 0.40;
    config.local.judge_unsure_high = 0.60;
    Settings { config, workflow: serde_json::from_value::<Workflow>(json!({"roles":{"judge":models.iter().map(|m| format!("fixture/{m}")).collect::<Vec<_>>()}})).unwrap(), instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: vec![] }
}

fn judge(base: &str, models: &[&str], timeout: u64) -> RemoteJudge {
    judge_with(&settings(models, timeout), base, models)
}

fn judge_with(settings: &Settings, base: &str, models: &[&str]) -> RemoteJudge {
    let cat: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"chat_completions","local":true,
        "models":models.iter().map(|m| json!({"id":m,"context":8000,"max_output":100,"price":{"input":2.0,"output":4.0}})).collect::<Vec<_>>()
    }]})).unwrap();
    RemoteJudge::from_parts(
        settings,
        tokio::runtime::Handle::current(),
        &cat,
        &|_| Some(Secret::new("fixture-secret")),
    )
    .unwrap()
}

// A server whose yes/no answer is `p`, and a judge with the band `low`-`high` from the settings.
async fn yes_no_with_band(p: f64, low: f64, high: f64, asks: usize) -> (Server, Arc<RemoteJudge>, Arc<Mutex<Vec<String>>>) {
    let mut body: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
    body["answers"]["q2"]["noul"] = json!(p);
    let server = Server::start((0..asks).map(|_| Reply::status(200, &body.to_string())).collect()).await;
    let mut settings = settings(&["judge"], 5000);
    settings.config.local.judge_unsure_low = low;
    settings.config.local.judge_unsure_high = high;
    let mut remote = judge_with(&settings, &server.base, &["judge"]);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let captured = warnings.clone();
    remote.set_warning_handler(Arc::new(move |text| captured.lock().unwrap().push(text.to_string())));
    (server, Arc::new(remote), warnings)
}

fn questions() -> Vec<Question> {
    vec![
        Question {
            kind: Kind::Choice,
            text: "Choose the colour.".into(),
            options: vec!["red".into(), "green".into(), "blue".into()],
        },
        Question {
            kind: Kind::Score,
            text: "Rate the change.".into(),
            options: vec!["low".into(), "medium".into(), "high".into()],
        },
        Question {
            kind: Kind::Noul,
            text: "Is it safe?".into(),
            options: vec!["unsafe".into(), "safe".into()],
        },
    ]
}

async fn ask(judge: Arc<RemoteJudge>, count: usize) -> Vec<Result<JudgeReply, JudgeError>> {
    tokio::task::spawn_blocking(move || {
        let cards: Vec<_> = (0..count)
            .map(|i| Card {
                text: if count == 1 {
                    "The change is small.".into()
                } else {
                    format!("card {i}")
                },
            })
            .collect();
        let context = JudgeContext {
            text: "project: fixture".into(),
            sha: "fixture-sha".into(),
        };
        let qs = questions();
        let reqs: Vec<_> = cards
            .iter()
            .map(|card| JudgeRequest {
                use_: Use::Scope,
                card,
                questions: &qs,
                context: Some(&context),
            })
            .collect();
        judge.ask_batch(&reqs)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn golden_request_decodes_choice_score_noul_and_checkpoint() {
    let server = Server::start(vec![Reply::status(200, RESPONSE)]).await;
    let judge = Arc::new(judge(&server.base, &["judge"], 5000));
    assert_eq!(judge.tier(), Tier::Remote);
    let reply = ask(judge, 1).await.remove(0).unwrap();
    assert_eq!(server.requests()[0].body, REQUEST.trim());
    assert_eq!(
        reply
            .answers
            .iter()
            .map(|a| a.decoded)
            .collect::<Vec<_>>(),
        [Decoded::Choice(2), Decoded::Score(1), Decoded::Noul(true)]
    );
    assert_eq!(reply.answers[0].probabilities, [0.1, 0.1, 0.8]);
    assert_eq!(reply.answers[1].probabilities, [0.05, 0.85, 0.1]);
    assert!(reply.answers.iter().all(|a| a.checkpoint == "checkpoint"));
    assert_eq!(reply.usage.unwrap().cost_usd, Some(0.00001));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_yes_no_band_comes_from_the_settings() {
    for (p, expected) in [
        (0.20, Decoded::Noul(false)),
        (0.95, Decoded::Noul(true)),
        (0.30, Decoded::Noul(false)),
        (0.60, Decoded::Unknown),
        (0.90, Decoded::Noul(true)),
    ] {
        let (_server, remote, _) = yes_no_with_band(p, 0.30, 0.90, 1).await;
        let reply = ask(remote, 1).await.remove(0).unwrap();
        assert_eq!(reply.answers[2].decoded, expected, "p {p}");
        assert_eq!(reply.answers[2].probabilities, [p as f32], "probabilities are kept for p {p}");
        // Choice and score keep their own rules whatever the yes/no band is.
        assert_eq!(reply.answers[0].decoded, Decoded::Choice(2));
        assert_eq!(reply.answers[1].decoded, Decoded::Score(1));
    }
    // A wider band on the same answer turns 0.83 from yes to unsure.
    let (_server, remote, _) = yes_no_with_band(0.83, 0.30, 0.90, 1).await;
    assert_eq!(ask(remote, 1).await.remove(0).unwrap().answers[2].decoded, Decoded::Unknown);
    let (_server, remote, _) = yes_no_with_band(0.83, 0.40, 0.60, 1).await;
    assert_eq!(ask(remote, 1).await.remove(0).unwrap().answers[2].decoded, Decoded::Noul(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reversed_or_out_of_range_band_falls_back_to_the_defaults_with_one_warning() {
    for (low, high) in [(0.8, 0.2), (-0.1, 0.5), (0.2, 1.5)] {
        // 0.5 is unsure under 0.30-0.90; a reversed band left in force would decide it.
        let (_server, remote, warnings) = yes_no_with_band(0.5, low, high, 2).await;
        for _ in 0..2 {
            let reply = ask(remote.clone(), 1).await.remove(0).unwrap();
            assert_eq!(reply.answers[2].decoded, Decoded::Unknown, "band {low}-{high}");
        }
        let warnings = warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("unsure band") && warnings[0].contains("0.30-0.90"), "{warnings:?}");
        let (_server, remote, _) = yes_no_with_band(0.95, low, high, 1).await;
        assert_eq!(ask(remote, 1).await.remove(0).unwrap().answers[2].decoded, Decoded::Noul(true));
    }
    let (_server, remote, warnings) = yes_no_with_band(0.5, 0.30, 0.90, 1).await;
    ask(remote, 1).await;
    assert!(warnings.lock().unwrap().is_empty(), "a good band warns about nothing");
}

#[test]
fn state_omits_absent_context_and_empty_role_disables_remote() {
    let card = Card {
        text: "card".into(),
    };
    let req = JudgeRequest {
        use_: Use::Scope,
        card: &card,
        questions: &[],
        context: None,
    };
    let wire = serde_json::to_value(build_request("judge", &req)).unwrap();
    assert_eq!(wire["state"], json!({"card":"card"}));
    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(RemoteJudge::from_settings(&settings(&[], 5000), rt.handle().clone()).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_errors_cool_each_model_and_next_model_is_tried_in_the_same_call() {
    for (status, expected) in [
        (401, JudgeError::Auth),
        (403, JudgeError::Auth),
        (429, JudgeError::RateLimited),
        (503, JudgeError::Server),
    ] {
        let server = Server::start(vec![
            Reply::status(status, "fixture-secret").header("retry-after", "6000"),
        ])
        .await;
        let remote = Arc::new(judge(&server.base, &["first"], 5000));
        assert_eq!(ask(remote.clone(), 1).await, [Err(expected)]);
        assert_eq!(
            ask(remote, 1).await,
            [Err(JudgeError::Unavailable("cooling"))]
        );
        assert_eq!(server.requests().len(), 1);
        let server = Server::start(vec![
            Reply::status(status, "fixture-secret"),
            Reply::status(200, RESPONSE),
        ])
        .await;
        let remote = Arc::new(judge(&server.base, &["first", "second"], 5000));
        assert!(ask(remote.clone(), 1).await[0].is_ok());
        assert_eq!(server.requests().len(), 2);
        assert_eq!(server.requests()[0].json()["model"], "first");
        assert_eq!(server.requests()[1].json()["model"], "second");
        assert!(ask(remote, 1).await[0].is_ok());
        assert_eq!(server.requests().len(), 3);
        assert_eq!(server.requests()[2].json()["model"], "second");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_key_never_sends_a_request_and_provider_path_round_trips() {
    let server = Server::start(vec![Reply::status(200, RESPONSE)]).await;
    let mut settings = settings(&["judge"], 5000);
    let cat: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":server.base,"key_env":[],"format":"chat_completions","local":false,"models":[]
    }]})).unwrap();
    let remote =
        RemoteJudge::from_parts(&settings, tokio::runtime::Handle::current(), &cat, &|_| {
            None
        })
        .unwrap();
    let remote = Arc::new(remote);
    assert_eq!(
        ask(remote.clone(), 1).await,
        [Err(JudgeError::Unavailable("no key"))]
    );
    assert_eq!(
        ask(remote, 1).await,
        [Err(JudgeError::Unavailable("cooling"))]
    );
    assert!(server.requests().is_empty());
    settings.config.providers.insert(
        "fixture".into(),
        teff_provider::ProviderSettings {
            decisions_path: Some("/configured".into()),
            ..Default::default()
        },
    );
    let serialized = serde_json::to_value(&settings.config).unwrap();
    assert_eq!(
        serde_json::from_value::<Config>(serialized.clone())
            .unwrap()
            .providers["fixture"]
            .decisions_path
            .as_deref(),
        Some("/configured")
    );
    assert_eq!(
        serialized["providers"]["fixture"]["decisions_path"],
        "/configured"
    );
    let remote =
        RemoteJudge::from_parts(&settings, tokio::runtime::Handle::current(), &cat, &|_| {
            Some(Secret::new("fixture-secret"))
        })
        .unwrap();
    assert!(ask(Arc::new(remote), 1).await[0].is_ok());
    assert_eq!(server.requests()[0].path, "/configured");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn noul_is_clamped_and_independent_batch_items_keep_successes() {
    for p in [-2.0, 2.0] {
        let mut body: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
        body["answers"]["q2"]["noul"] = json!(p);
        let server = Server::start(vec![Reply::status(200, &body.to_string())]).await;
        let reply = ask(Arc::new(judge(&server.base, &["judge"], 5000)), 1)
            .await
            .remove(0)
            .unwrap();
        assert_eq!(
            reply.answers[2].probabilities,
            [if p < 0.0 { 0.0 } else { 1.0 }]
        );
    }
    let server = Server::start(vec![
        Reply::status(200, RESPONSE),
        Reply::status(503, "unavailable"),
    ])
    .await;
    let replies = ask(Arc::new(judge(&server.base, &["judge"], 5000)), 2).await;
    assert_eq!(replies.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(replies.iter().filter(|r| **r == Err(JudgeError::Server)).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_and_dropped_connection_are_distinct_and_do_not_retry() {
    for (hang, expected) in [
        (true, JudgeError::Timeout),
        (false, JudgeError::Unavailable("connection")),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let server = tokio::spawn(async move {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut bytes = [0u8; 8192];
            let _ = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut bytes)).await;
            seen.fetch_add(1, Ordering::SeqCst);
            if hang {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        let remote = Arc::new(judge(&base, &["first"], 100));
        assert_eq!(ask(remote.clone(), 1).await, [Err(expected)]);
        assert_eq!(
            ask(remote, 1).await,
            [Err(JudgeError::Unavailable("cooling"))]
        );
        assert_eq!(count.load(Ordering::SeqCst), 1);
        server.await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_questions_are_unknown_with_one_warning_and_no_model_fallback() {
    let mut cases = vec!["{".into()];
    for change in ["type", "label", "sum"] {
        let mut value: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
        match change {
            "type" => value["answers"]["q0"]["type"] = json!("score"),
            "label" => {
                value["answers"]["q0"]["probabilities"]
                    .as_object_mut()
                    .unwrap()
                    .remove("0_red");
            }
            _ => {
                value["answers"]["q0"]["probabilities"] =
                    json!({"0_red":0.1,"1_green":0.1,"2_blue":0.2})
            }
        }
        cases.push(value.to_string());
    }
    let mut missing: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
    missing["answers"].as_object_mut().unwrap().remove("q0");
    cases.push(missing.to_string());
    for body in cases {
        let server = Server::start(vec![Reply::status(200, &body)]).await;
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let captured = warnings.clone();
        let mut remote = judge(&server.base, &["first", "second"], 5000);
        remote.set_warning_handler(Arc::new(move |text| {
            captured.lock().unwrap().push(text.to_string())
        }));
        let remote = Arc::new(remote);
        for _ in 0..2 {
            let reply = ask(remote.clone(), 1).await.remove(0).unwrap();
            assert_eq!(reply.answers[0].decoded, Decoded::Unknown);
            if body != "{" {
                assert_eq!(reply.answers[1].decoded, Decoded::Score(1));
            }
        }
        assert_eq!(server.requests().len(), 2);
        assert!(
            server
                .requests()
                .iter()
                .all(|r| r.json()["model"] == "first")
        );
        assert_eq!(*warnings.lock().unwrap(), ["judge remote: malformed reply"]);
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<JudgeReply>>);
impl AnswerSink for Sink {
    fn record(&self, _: Use, _: &Card, _: &Question, _: &Answer) {}
    fn usage(&self, _: Use, reply: &JudgeReply) {
        self.0.lock().unwrap().push(reply.clone());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asker_receives_usage_and_cost_is_calculated_when_absent() {
    for explicit in [true, false] {
        let body = if explicit {
            RESPONSE.into()
        } else {
            RESPONSE
                .replace(",\"cost\":0.00001", "")
                .replace("\"checkpoint\"", "\"\"")
        };
        let server = Server::start(vec![Reply::status(200, &body)]).await;
        let remote = Arc::new(judge(&server.base, &["judge"], 5000));
        let sink = Arc::new(Sink::default());
        let recorded = sink.clone();
        let answers = tokio::task::spawn_blocking(move || {
            let asker = Asker::new(Arc::new(|text: &str| text.len()), Some(sink));
            asker.set_remote(remote);
            asker.set_mode(JudgeMode::Remote);
            asker.ask(
                Use::Scope,
                &Card {
                    text: "small change".into(),
                },
                &questions(),
            )
        })
        .await
        .unwrap();
        assert_eq!(answers[0].decoded, Decoded::Choice(2));
        let recorded = recorded.0.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let usage = recorded[0].usage.as_ref().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 1));
        let expected = if explicit { 0.00001 } else { 0.000024 };
        assert!((usage.cost_usd.unwrap() - expected).abs() < 1e-12);
        if !explicit {
            assert!(answers.iter().all(|a| a.checkpoint == "judge"));
        }
        assert!(!format!("{recorded:?}").contains("fixture-secret"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_is_bounded_to_four_concurrent_requests_and_keeps_input_order() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let high = peak.clone();
    let server = tokio::spawn(async move {
        let mut handles = Vec::new();
        for _ in 0..9 {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let active = active.clone();
            let high = high.clone();
            handles.push(tokio::spawn(async move {
                let mut bytes = Vec::new();
                for _ in 0..64 {
                    let mut chunk = [0u8; 8192];
                    let n = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut chunk))
                        .await
                        .unwrap()
                        .unwrap();
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(head) = bytes.windows(4).position(|p| p == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&bytes[..head]);
                        let length = header
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap();
                        if bytes.len() >= head + 4 + length {
                            break;
                        }
                    }
                }
                let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                high.fetch_max(n, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                let head = bytes.windows(4).position(|p| p == b"\r\n\r\n").unwrap() + 4;
                let request: serde_json::Value = serde_json::from_slice(&bytes[head..]).unwrap();
                let mut body: serde_json::Value = serde_json::from_str(RESPONSE).unwrap();
                body["model"] = request["state"]["card"].clone();
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
    });
    let replies = ask(Arc::new(judge(&base, &["judge"], 5000)), 9).await;
    server.await.unwrap();
    assert_eq!(replies.len(), 9);
    assert!(replies.iter().all(Result::is_ok));
    assert_eq!(
        replies
            .iter()
            .map(|r| r.as_ref().unwrap().model.clone())
            .collect::<Vec<_>>(),
        (0..9).map(|i| format!("card {i}")).collect::<Vec<_>>()
    );
    assert!((2..=4).contains(&peak.load(Ordering::SeqCst)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_judge_with_every_model_cooling_or_failed_auth_is_not_usable() {
    for (status, models) in [(401, ["only"].as_slice()), (503, ["first", "second"].as_slice())] {
        let replies = models.iter().map(|_| Reply::status(status, "fixture-secret")).collect();
        let server = Server::start(replies).await;
        let remote = Arc::new(judge(&server.base, models, 5000));
        assert!(remote.usable());
        ask(remote.clone(), 1).await;
        assert!(!remote.usable());
    }
}

#[test]
fn ask_batch_inside_a_current_thread_or_multi_thread_runtime_does_not_panic() {
    let host = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let server = host.block_on(Server::start(vec![Reply::status(200, RESPONSE)]));
    let remote = Arc::new(host.block_on(async { judge(&server.base, &["judge"], 5000) }));
    let call = |remote: Arc<RemoteJudge>| {
        let card = Card {
            text: "The change is small.".into(),
        };
        let qs = questions();
        let reqs = [JudgeRequest {
            use_: Use::Scope,
            card: &card,
            questions: &qs,
            context: None,
        }];
        remote.ask_batch(&reqs)
    };
    let current = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let from_current = current.block_on(async { call(remote.clone()) });
    assert_eq!(from_current.len(), 1);
    assert_eq!(from_current[0].as_ref().unwrap().model, "checkpoint");
    let multi = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let from_multi = multi.block_on(async { call(remote.clone()) });
    assert_eq!(from_multi[0].as_ref().unwrap().model, "checkpoint");
    let spawned =
        multi.block_on(async { tokio::spawn(async move { call(remote) }).await.unwrap() });
    assert!(spawned[0].is_ok());
    assert_eq!(server.requests().len(), 3);
}
