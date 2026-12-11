#[path = "../../teff-provider/tests/support/mod.rs"]
mod support;

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use support::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::judge_remote::RemoteJudge;
use teff_core::judge_transport::{
    DecisionTransport, JevTransport, Source, TransportError, TransportLimits, TransportReply, source_of,
};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeContext, JudgeError, JudgeReply, JudgeRequest};
use teff_gate::protocol::{Card, Decoded, Kind, Question};
use teff_provider::catalogue::Catalogue;
use teff_provider::decisions::{DecisionsData, resolve_url};
use teff_provider::{Registry, Secret};

const RESPONSE: &str = include_str!("../../teff-provider/tests/fixtures/decisions/response.json");
const REQUEST: &str = include_str!("../../teff-provider/tests/fixtures/decisions/request.json");

/// A transport that returns the queued results in order and counts its calls.
struct Fake {
    model: &'static str,
    results: Mutex<VecDeque<Result<TransportReply, TransportError>>>,
    calls: AtomicUsize,
}

impl Fake {
    fn new(model: &'static str, results: Vec<Result<TransportReply, TransportError>>) -> Arc<Fake> {
        Arc::new(Fake { model, results: Mutex::new(results.into()), calls: AtomicUsize::new(0) })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        Source::Jev
    }

    fn model(&self) -> &str {
        self.model
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: 1, max_questions: 12, max_tokens: 800 }
    }

    fn send<'a>(
        &'a self,
        _reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self.results.lock().unwrap().pop_front().unwrap_or(Err(TransportError::Unavailable("empty")));
        Box::pin(async move { next })
    }
}

fn yes_with(p: f32, model: &str) -> Result<TransportReply, TransportError> {
    Ok(TransportReply { model: model.into(), answers: vec![vec![Some(vec![p])]], usage: None })
}

fn settings(cooldown_s: u64) -> Settings {
    let mut config = Config::default();
    config.judge.timeout_ms = 5000;
    config.judge.cooldown_s = cooldown_s;
    config.judge.consent.google = true;
    config.judge.consent.jev = true;
    Settings {
        config,
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    }
}

fn judge_over(cooldown_s: u64, transports: Vec<Arc<dyn DecisionTransport>>) -> Arc<RemoteJudge> {
    Arc::new(RemoteJudge::from_transports(&settings(cooldown_s), tokio::runtime::Handle::current(), transports).unwrap())
}

fn one_question() -> Vec<Question> {
    vec![Question { kind: Kind::Noul, text: "Is it safe?".into(), options: vec!["unsafe".into(), "safe".into()] }]
}

async fn ask(judge: Arc<RemoteJudge>) -> Result<JudgeReply, JudgeError> {
    tokio::task::spawn_blocking(move || {
        let card = Card { text: "The change is small.".into() };
        let qs = one_question();
        let reqs = [JudgeRequest { use_: Use::Scope, card: &card, questions: &qs, context: None }];
        judge.ask_batch(&reqs).remove(0)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_transport_answers_pass_through_the_band() {
    let fake = Fake::new("fake", vec![yes_with(0.95, "fake"), yes_with(0.5, "fake")]);
    let judge = judge_over(60, vec![fake]);
    let yes = ask(judge.clone()).await.unwrap();
    assert_eq!(yes.answers[0].decoded, Decoded::Noul(true));
    let unsure = ask(judge).await.unwrap();
    assert_eq!(unsure.answers[0].decoded, Decoded::Unknown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_errors_map_to_judge_errors() {
    let unavailable = JudgeError::Unavailable("connection");
    let cases = [
        (TransportError::Auth, JudgeError::Auth),
        (TransportError::RateLimited { retry_after: None }, JudgeError::RateLimited),
        (TransportError::Server { status: 500 }, JudgeError::Server),
        (TransportError::Timeout, JudgeError::Timeout),
        (TransportError::LimitExceeded { rule: "too many".into() }, unavailable),
        (TransportError::Blocked { code: "safety".into() }, unavailable),
        (TransportError::Malformed, unavailable),
        (TransportError::Unavailable("x"), unavailable),
    ];
    for (error, expected) in cases {
        let judge = judge_over(60, vec![Fake::new("fake", vec![Err(error.clone())])]);
        assert_eq!(ask(judge).await, Err(expected), "{error:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_transport_is_tried_after_the_first_fails() {
    let first = Fake::new("first", vec![Err(TransportError::Server { status: 503 })]);
    let second = Fake::new("second", vec![yes_with(0.95, "second-model"), yes_with(0.95, "second-model")]);
    let judge = judge_over(60, vec![first.clone(), second.clone()]);
    let reply = ask(judge.clone()).await.unwrap();
    assert_eq!(reply.model, "second-model");
    assert_eq!((first.calls(), second.calls()), (1, 1));
    ask(judge).await.unwrap();
    assert_eq!((first.calls(), second.calls()), (1, 2), "the first transport is in cooldown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retry_after_sets_the_cooldown() {
    let fake = Fake::new(
        "fake",
        vec![Err(TransportError::RateLimited { retry_after: Some(Duration::from_secs(5)) }), yes_with(0.95, "fake")],
    );
    let judge = judge_over(1, vec![fake.clone()]);
    assert_eq!(ask(judge.clone()).await, Err(JudgeError::RateLimited));
    // The configured cooldown (1 s) is over; the reply's 5 s is not.
    tokio::time::sleep(Duration::from_millis(1300)).await;
    assert_eq!(ask(judge).await, Err(JudgeError::Unavailable("cooling")));
    assert_eq!(fake.calls(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jev_transport_sends_the_recorded_request() {
    let server = Server::start(vec![Reply::status(200, RESPONSE)]).await;
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":server.base,"key_env":[],"format":"chat_completions","local":true,
        "models":[{"id":"judge","context":8000,"max_output":100,"price":{"input":2.0,"output":4.0}}]
    }]}))
    .unwrap();
    let entry = Registry::from_catalogue(&catalogue, &BTreeMap::new()).unwrap().provider("fixture").unwrap().clone();
    let url = resolve_url(&entry.base_url, None, &DecisionsData::default(), &entry.id);
    let transport =
        JevTransport::new(entry, Some(Secret::new("fixture-secret")), url, "judge".into(), None, None).unwrap();
    assert_eq!(transport.limits(), TransportLimits { max_items: 1, max_questions: 12, max_tokens: 800 });

    let card = Card { text: "The change is small.".into() };
    let context = JudgeContext { text: "project: fixture".into(), sha: "fixture-sha".into() };
    let qs = vec![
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
        Question { kind: Kind::Noul, text: "Is it safe?".into(), options: vec!["unsafe".into(), "safe".into()] },
    ];
    let reqs = [JudgeRequest { use_: Use::Scope, card: &card, questions: &qs, context: Some(&context) }];
    let reply = transport.send(&reqs, Duration::from_secs(5)).await.unwrap();
    assert_eq!(server.requests()[0].body, REQUEST.trim());
    assert_eq!(reply.model, "checkpoint");
    assert_eq!(
        reply.answers,
        vec![vec![Some(vec![0.1, 0.1, 0.8]), Some(vec![0.05, 0.85, 0.1]), Some(vec![0.83])]]
    );
    assert_eq!(reply.usage.unwrap().cost_usd, Some(0.00001));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn from_transports_with_none_is_none() {
    let judge = RemoteJudge::from_transports(&settings(60), tokio::runtime::Handle::current(), Vec::new());
    assert!(judge.is_none());
}

#[test]
fn source_of_maps_google_and_everything_else() {
    assert_eq!(source_of("google"), Source::Google);
    for id in ["openrouter", "vercel", "typesafe", "custom"] {
        assert_eq!(source_of(id), Source::Jev, "{id}");
    }
    assert_eq!((Source::Google.as_str(), Source::Google.vendor()), ("google", "Google"));
    assert_eq!((Source::Jev.as_str(), Source::Jev.vendor()), ("jev", "Jev"));
}
