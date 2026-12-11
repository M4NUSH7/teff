mod support;
#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use server::{Reply, Server};
use support::{FakeClock, FakeSleep};
use teff_core::gate::store::RequestStatus;
use teff_core::judge_avail::{Availability, Lane};
use teff_core::judge_cache::{AnswerCache, CacheKey, key_for};
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_gemini::GeminiTransport;
use teff_core::judge_router::{
    CALIBRATED, GATING, LaneInfo, LaneReportState, MEASURED, RequestLog, RouterCfg, SourcePref, SourceRouter,
    primary_for, primary_with,
};
use teff_core::judge_source::SourceState;
use teff_core::judge_transport::{DecisionTransport, JevTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, JudgeUsage};
use teff_gate::protocol::{Card, Decoded, Kind, Question};
use teff_provider::catalogue::Catalogue;
use teff_provider::gemini_decision::GeminiClient;
use teff_provider::{ProviderEntry, Registry, Secret};

const TAG: &str = "aaaa";
const SOURCES: [Source; 2] = [Source::Google, Source::Jev];

type Answers = Vec<Result<JudgeReply, JudgeError>>;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn other(source: Source) -> Source {
    match source {
        Source::Google => Source::Jev,
        Source::Jev => Source::Google,
    }
}

fn provider_of(source: Source) -> &'static str {
    match source {
        Source::Google => "google",
        Source::Jev => "openrouter",
    }
}

fn pref_of(source: Source) -> SourcePref {
    match source {
        Source::Google => SourcePref::Google,
        Source::Jev => SourcePref::Jev,
    }
}

fn wide() -> TransportLimits {
    TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
}

// ---- recorded replies and transports ----

/// A recorded reply: `{status, headers, body}` in `fixtures/decisions/<source>_<case>.json`.
fn recorded(source: Source, case: &str) -> Reply {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/decisions")
        .join(format!("{}_{case}.json", source.as_str()));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let value: Value = serde_json::from_str(&text).unwrap();
    let mut reply = Reply::status(value["status"].as_u64().unwrap() as u16, &value["body"].to_string());
    for (name, header) in value["headers"].as_object().unwrap() {
        reply = reply.header(name, header.as_str().unwrap());
    }
    reply
}

fn entry(id: &str, base: &str, format: &str) -> ProviderEntry {
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":id,"name":"Fixture","base_url":base,"key_env":[],"format":format,"local":true,"models":[]
    }]}))
    .unwrap();
    Registry::from_catalogue(&catalogue, &BTreeMap::new()).unwrap().provider(id).unwrap().clone()
}

#[derive(Clone, Debug)]
struct Call {
    cards: Vec<String>,
    questions: usize,
}

type Rule = Box<dyn Fn(usize, &Call) -> Result<f32, TransportError> + Send + Sync>;

/// A transport that runs a rule per call; `Ok(p)` answers every question with probability `p`.
struct Fake {
    source: Source,
    model: &'static str,
    limits: TransportLimits,
    rule: Rule,
    calls: Mutex<Vec<Call>>,
}

impl Fake {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        self.source
    }

    fn model(&self) -> &str {
        self.model
    }

    fn limits(&self) -> TransportLimits {
        self.limits
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        let call = Call {
            cards: reqs.iter().map(|r| r.card.text.clone()).collect(),
            questions: reqs.iter().map(|r| r.questions.len()).sum(),
        };
        let index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(call.clone());
            calls.len() - 1
        };
        let result = (self.rule)(index, &call).map(|p| TransportReply {
            model: self.model.to_string(),
            answers: reqs.iter().map(|r| r.questions.iter().map(|_| Some(vec![p])).collect()).collect(),
            usage: Some(JudgeUsage { input_tokens: 10, output_tokens: 1, cost_usd: None }),
        });
        Box::pin(async move {
            tokio::task::yield_now().await;
            result
        })
    }
}

/// One side of the router: a source's transport and a way to count what it received.
struct Side {
    transport: Arc<dyn DecisionTransport>,
    server: Option<Server>,
    fake: Option<Arc<Fake>>,
}

impl Side {
    fn requests(&self) -> usize {
        match (&self.server, &self.fake) {
            (Some(server), _) => server.requests().len(),
            (_, Some(fake)) => fake.calls().len(),
            _ => 0,
        }
    }

    fn calls(&self) -> Vec<Call> {
        self.fake.as_ref().expect("a scripted side").calls()
    }
}

/// A side whose transport talks to a local server that replays the recorded `cases` in order.
async fn served(source: Source, cases: &[&str]) -> Side {
    let server = Server::start(cases.iter().map(|case| recorded(source, case)).collect()).await;
    let transport: Arc<dyn DecisionTransport> = match source {
        Source::Google => Arc::new(GeminiTransport::new(
            entry("google-fixture", &server.base, "gemini"),
            Some(Secret::new("fixture-key")),
            GeminiClient::new().unwrap(),
        )),
        Source::Jev => Arc::new(
            JevTransport::new(
                entry("jev-fixture", &server.base, "chat_completions"),
                Some(Secret::new("fixture-key")),
                format!("{}/decide", server.base),
                "jev-fixture".into(),
                None,
                None,
            )
            .unwrap(),
        ),
    };
    Side { transport, server: Some(server), fake: None }
}

/// A side that answers by `rule`.
fn scripted(source: Source, model: &'static str, limits: TransportLimits, rule: Rule) -> Side {
    let fake = Arc::new(Fake { source, model, limits, rule, calls: Mutex::new(Vec::new()) });
    Side { transport: fake.clone(), server: None, fake: Some(fake) }
}

fn answering(source: Source, p: f32) -> Side {
    scripted(source, model_of(source), wide(), Box::new(move |_, _| Ok(p)))
}

fn failing(source: Source, error: TransportError) -> Side {
    scripted(source, model_of(source), wide(), Box::new(move |_, _| Err(error.clone())))
}

fn model_of(source: Source) -> &'static str {
    match source {
        Source::Google => "fake-google",
        Source::Jev => "fake-jev",
    }
}

// ---- requests ----

fn noul(text: &str) -> Question {
    Question { kind: Kind::Noul, text: text.to_string(), options: vec!["unsafe".into(), "safe".into()] }
}

struct Items {
    cards: Vec<Card>,
    questions: Vec<Vec<Question>>,
}

impl Items {
    fn from(rows: Vec<(String, Vec<Question>)>) -> Items {
        Items {
            cards: rows.iter().map(|(text, _)| Card { text: text.clone() }).collect(),
            questions: rows.into_iter().map(|(_, questions)| questions).collect(),
        }
    }

    fn texts(texts: &[&str]) -> Items {
        Items::from(texts.iter().map(|t| (t.to_string(), vec![noul("is it ok")])).collect())
    }

    fn new(count: usize) -> Items {
        Items::from((0..count).map(|i| (format!("card-{i}"), vec![noul("is it ok")])).collect())
    }

    fn reqs(&self) -> Vec<JudgeRequest<'_>> {
        self.cards
            .iter()
            .zip(&self.questions)
            .map(|(card, questions)| JudgeRequest { use_: Use::Scope, card, questions, context: None })
            .collect()
    }
}

// ---- the router under test ----

#[derive(Default)]
struct Log(Mutex<Vec<(Source, RequestStatus, u32)>>);

impl Log {
    fn rows(&self) -> Vec<(Source, RequestStatus, u32)> {
        self.0.lock().unwrap().clone()
    }
}

impl RequestLog for Log {
    fn record(&self, source: Source, status: RequestStatus, questions: u32) {
        self.0.lock().unwrap().push((source, status, questions));
    }
}

/// A cache over a map; a hit is what `put` stored for the same source, model, question and card.
type CacheKey = (Source, String, String, String);

#[derive(Default)]
struct MapCache(Mutex<HashMap<CacheKey, Vec<f32>>>);

impl MapCache {
    fn put(&self, source: Source, model: &str, card: &Card, question: &Question, probabilities: Vec<f32>) {
        let key = key_for(source, model, card, question);
        self.0.lock().unwrap().insert((key.source, key.model, key.question_sha, key.card_sha), probabilities);
    }
}

impl AnswerCache for MapCache {
    fn get(&self, key: &CacheKey) -> Option<Vec<f32>> {
        let k = (key.source, key.model.clone(), key.question_sha.clone(), key.card_sha.clone());
        self.0.lock().unwrap().get(&k).cloned()
    }
}

#[derive(Clone)]
struct Setup {
    pref: SourcePref,
    /// Only this source is configured as a lane.
    only: Option<Source>,
    /// Only this source has consent.
    consent_only: Option<Source>,
    cache: Option<Arc<dyn AnswerCache>>,
    bands: Arc<dyn Fn(Source) -> (f32, f32) + Send + Sync>,
}

impl Setup {
    fn new(pref: SourcePref) -> Setup {
        Setup { pref, only: None, consent_only: None, cache: None, bands: Arc::new(|_| (0.30, 0.90)) }
    }
}

struct Rig {
    clock: FakeClock,
    sleep: FakeSleep,
    google: Side,
    jev: Side,
    lanes: [Arc<Lane>; 2],
    notices: Arc<Mutex<Vec<String>>>,
    log: Arc<Log>,
    setup: Setup,
    router: Arc<SourceRouter>,
}

impl Rig {
    fn new(setup: Setup, google: Side, jev: Side) -> Rig {
        let clock = FakeClock::new();
        let sleep = FakeSleep::with_clock(&clock);
        let lanes = [
            Arc::new(Lane::new(google.transport.clone(), 4)),
            Arc::new(Lane::new(jev.transport.clone(), 4)),
        ];
        let notices = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::new(Log::default());
        let router = build_router(&setup, &lanes, &clock, &sleep, &notices, &log, TAG);
        Rig { clock, sleep, google, jev, lanes, notices, log, setup, router }
    }

    /// A router over this rig's lanes with `tag` as every lane's key tag.
    fn make_router(&self, tag: &str) -> Arc<SourceRouter> {
        build_router(&self.setup, &self.lanes, &self.clock, &self.sleep, &self.notices, &self.log, tag)
    }

    fn side(&self, source: Source) -> &Side {
        match source {
            Source::Google => &self.google,
            Source::Jev => &self.jev,
        }
    }

    fn lane(&self, source: Source) -> &Arc<Lane> {
        match source {
            Source::Google => &self.lanes[0],
            Source::Jev => &self.lanes[1],
        }
    }

    fn availability(&self, source: Source) -> Availability {
        self.lane(source).availability(self.clock.now(), TAG)
    }

    async fn ask(&self, items: Items) -> Answers {
        ask_with(self.router.clone(), items).await
    }

    fn notices(&self) -> Vec<String> {
        self.notices.lock().unwrap().clone()
    }
}

fn build_router(
    setup: &Setup,
    lanes: &[Arc<Lane>; 2],
    clock: &FakeClock,
    sleep: &FakeSleep,
    notices: &Arc<Mutex<Vec<String>>>,
    log: &Arc<Log>,
    tag: &str,
) -> Arc<SourceRouter> {
    let infos: Vec<LaneInfo> = [(Source::Google, 0), (Source::Jev, 1)]
        .into_iter()
        .filter(|(source, _)| setup.only.is_none_or(|only| only == *source))
        .map(|(source, i)| LaneInfo {
            lane: lanes[i].clone(),
            provider: provider_of(source).to_string(),
            key_tag: tag.to_string(),
        })
        .collect();
    let consent_only = setup.consent_only;
    let consent: Arc<dyn Fn(Source) -> bool + Send + Sync> =
        Arc::new(move |source| consent_only.is_none_or(|only| only == source));
    let cfg = RouterCfg {
        pref: setup.pref,
        dispatch: DispatchCfg {
            single_timeout: secs(5),
            batch_timeout: secs(5),
            cooldown: secs(60),
            count: Arc::new(words),
            sleep: sleep.sleep_fn(),
        },
        bands: setup.bands.clone(),
        max_card_tokens: 800,
        now: Arc::new(clock.now_fn()),
    };
    let notices = notices.clone();
    Arc::new(SourceRouter::new(
        cfg,
        infos,
        consent,
        setup.cache.clone(),
        log.clone(),
        Arc::new(move |text| notices.lock().unwrap().push(text.to_string())),
        tokio::runtime::Handle::current(),
    ))
}

async fn ask_with(router: Arc<SourceRouter>, items: Items) -> Answers {
    tokio::task::spawn_blocking(move || router.ask_batch(&items.reqs())).await.unwrap()
}

/// A rig whose `primary` source is served by `primary_cases` and the other by `other_cases`.
async fn rows(primary: Source, primary_cases: &[&str], other_cases: &[&str]) -> Rig {
    let (first, second) = (served(primary, primary_cases).await, served(other(primary), other_cases).await);
    place(Setup::new(pref_of(primary)), primary, first, second)
}

fn place(setup: Setup, primary: Source, first: Side, second: Side) -> Rig {
    match primary {
        Source::Google => Rig::new(setup, first, second),
        Source::Jev => Rig::new(setup, second, first),
    }
}

fn decoded(result: &Result<JudgeReply, JudgeError>) -> Decoded {
    result.as_ref().unwrap().answers[0].decoded
}

fn provider_of_reply(result: &Result<JudgeReply, JudgeError>) -> String {
    result.as_ref().unwrap().provider.clone()
}

fn is_open(availability: Availability) -> bool {
    matches!(availability, Availability::Open { until: Some(_) })
}

/// The breaker of `source` is open for `window` seconds, give or take a second.
fn assert_open_for(rig: &Rig, source: Source, window: u64) {
    rig.clock.advance(secs(window - 2));
    assert!(is_open(rig.availability(source)), "{source:?} open before the deadline");
    rig.clock.advance(secs(4));
    assert_eq!(rig.availability(source), Availability::Probe, "{source:?} probes after the deadline");
}

// ---- the fallback table of A.7, in both directions ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_timeout_or_5xx_retries_on_the_other_and_opens_the_breaker() {
    for primary in SOURCES {
        let rig = rows(primary, &["err_503"], &["ok"]).await;
        let first = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&first[0]), provider_of(other(primary)), "{primary:?}");
        assert_eq!(decoded(&first[0]), Decoded::Noul(true));
        assert!(is_open(rig.availability(primary)));
        assert_eq!(rig.lane(primary).last_reason().as_deref(), Some("503"));
        // Within 60 s the next call goes straight to the other source.
        rig.clock.advance(secs(30));
        let second = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&second[0]), provider_of(other(primary)));
        assert_eq!((rig.side(primary).requests(), rig.side(other(primary)).requests()), (1, 2), "{primary:?}");
        // The first call after 60 s probes the primary again.
        rig.clock.advance(secs(31));
        assert_eq!(rig.availability(primary), Availability::Probe);
        let third = rig.ask(Items::new(1)).await;
        assert_eq!(rig.side(primary).requests(), 2, "{primary:?} was probed once");
        assert_eq!(provider_of_reply(&third[0]), provider_of(other(primary)));
        assert!(is_open(rig.availability(primary)), "a failed probe reopens the breaker");

        // A delayed reply past the timeout is the same row.
        let slow = failing(primary, TransportError::Timeout);
        let ok = served(other(primary), &["ok"]).await;
        let rig = place(Setup::new(pref_of(primary)), primary, slow, ok);
        let answers = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&answers[0]), provider_of(other(primary)));
        assert_eq!(rig.lane(primary).last_reason().as_deref(), Some("timeout"));
        assert_open_for(&rig, primary, 60);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_short_429_waits_and_retries_the_same_source() {
    for primary in SOURCES {
        let rig = rows(primary, &["err_429_short", "ok"], &["ok"]).await;
        let answers = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&answers[0]), provider_of(primary), "{primary:?}");
        assert_eq!(decoded(&answers[0]), Decoded::Noul(true));
        assert_eq!(rig.side(primary).requests(), 2);
        assert_eq!(rig.side(other(primary)).requests(), 0, "the other source got no request");
        let waits = rig.sleep.waits();
        assert_eq!(waits.len(), 1, "{waits:?}");
        assert!(waits[0] > Duration::ZERO && waits[0] <= secs(2), "{waits:?}");
        assert!(rig.notices().iter().all(|n| !n.contains("unavailable")), "no notice of a switch: {:?}", rig.notices());
        assert_eq!(rig.availability(primary), Availability::Closed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_long_or_missing_429_goes_to_the_other_and_halves_concurrency() {
    for primary in SOURCES {
        for (case, window) in [("err_429_long", 30), ("err_429_none", 60)] {
            let rig = rows(primary, &[case], &["ok"]).await;
            assert_eq!(rig.lane(primary).concurrency(), 4);
            let answers = rig.ask(Items::new(1)).await;
            assert_eq!(provider_of_reply(&answers[0]), provider_of(other(primary)), "{primary:?} {case}");
            assert_eq!(rig.side(primary).requests(), 1, "{primary:?} {case}");
            assert_eq!(rig.lane(primary).concurrency(), 2, "{primary:?} {case}: halved");
            assert_eq!(rig.lane(primary).last_reason().as_deref(), Some("rate limited"));
            assert_open_for(&rig, primary, window);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_401_goes_to_the_other_and_reports_the_key_once() {
    for primary in SOURCES {
        let rig = rows(primary, &["err_401"], &["ok"]).await;
        let first = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&first[0]), provider_of(other(primary)), "{primary:?}");
        assert_eq!(rig.availability(primary), Availability::Open { until: None });
        let second = rig.ask(Items::new(1)).await;
        assert_eq!(provider_of_reply(&second[0]), provider_of(other(primary)));
        let said = rig.notices().iter().filter(|n| n.contains("key rejected")).count();
        assert_eq!(said, 1, "{:?}", rig.notices());
        // A rejected key is not retried, however long it has been.
        rig.clock.advance(secs(3600));
        rig.ask(Items::new(1)).await;
        assert_eq!(rig.side(primary).requests(), 1, "{primary:?} stays out");
        // A router built with another key tag tries the primary again.
        let rekeyed = rig.make_router("bbbb");
        ask_with(rekeyed, Items::new(1)).await;
        assert_eq!(rig.side(primary).requests(), 2, "{primary:?} is tried with the new key");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_400_limit_splits_on_the_same_source() {
    for primary in SOURCES {
        let limit = scripted(
            primary,
            model_of(primary),
            wide(),
            Box::new(|_, call| {
                if call.cards.len() > 2 {
                    Err(TransportError::LimitExceeded { rule: "too many questions".into() })
                } else {
                    Ok(0.95)
                }
            }),
        );
        let rig = place(Setup::new(pref_of(primary)), primary, limit, answering(other(primary), 0.05));
        let answers = rig.ask(Items::new(4)).await;
        assert_eq!(answers.len(), 4);
        for answer in &answers {
            assert_eq!(provider_of_reply(answer), provider_of(primary), "{primary:?}");
            assert_eq!(decoded(answer), Decoded::Noul(true));
        }
        let calls = rig.side(primary).calls();
        assert!(calls.iter().any(|c| c.cards.len() == 4) && calls.len() > 1, "{calls:?}");
        assert_eq!(rig.side(other(primary)).requests(), 0, "no fallback");
        assert!(rig.notices().iter().all(|n| !n.contains("unavailable")), "{:?}", rig.notices());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_400_blocked_tries_the_other_once_then_rules() {
    let texts = ["card-0", "card-1", "card-blocked", "card-3"];
    let blocks = |call: &Call| call.cards.iter().any(|c| c == "card-blocked");
    for primary in SOURCES {
        // The other source answers the blocked item.
        let first = scripted(
            primary,
            model_of(primary),
            wide(),
            Box::new(move |_, call| if blocks(call) { Err(TransportError::Blocked { code: "safety".into() }) } else { Ok(0.95) }),
        );
        let rig = place(Setup::new(pref_of(primary)), primary, first, answering(other(primary), 0.05));
        let answers = rig.ask(Items::texts(&texts)).await;
        for i in [0, 1, 3] {
            assert_eq!(provider_of_reply(&answers[i]), provider_of(primary), "{primary:?} item {i}");
        }
        assert_eq!(provider_of_reply(&answers[2]), provider_of(other(primary)));
        assert_eq!(decoded(&answers[2]), Decoded::Noul(false));
        let calls = rig.side(other(primary)).calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].cards, vec!["card-blocked".to_string()]);

        // Both block: the item alone is an error, the rest of the call is unaffected.
        let both = |source: Source| {
            scripted(
                source,
                model_of(source),
                wide(),
                Box::new(move |_, call| if blocks(call) { Err(TransportError::Blocked { code: "safety".into() }) } else { Ok(0.95) }),
            )
        };
        let rig = place(Setup::new(pref_of(primary)), primary, both(primary), both(other(primary)));
        let answers = rig.ask(Items::texts(&texts)).await;
        assert_eq!(answers[2], Err(JudgeError::Unavailable("blocked")), "{primary:?}");
        for i in [0, 1, 3] {
            assert_eq!(provider_of_reply(&answers[i]), provider_of(primary), "{primary:?} item {i}");
            assert_eq!(decoded(&answers[i]), Decoded::Noul(true));
        }
        assert_eq!(rig.side(other(primary)).calls().len(), 1, "one try on the other source");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_other_not_configured_or_no_consent_means_rules() {
    for primary in SOURCES {
        for (name, only, consent_only) in [("one lane", Some(primary), None), ("no consent", None, Some(primary))] {
            let mut setup = Setup::new(pref_of(primary));
            setup.only = only;
            setup.consent_only = consent_only;
            let (first, second) = (served(primary, &["err_503"]).await, served(other(primary), &["ok"]).await);
            let rig = place(setup, primary, first, second);
            let answers = rig.ask(Items::new(3)).await;
            assert_eq!(answers.len(), 3);
            for answer in &answers {
                assert_eq!(*answer, Err(JudgeError::Server), "{primary:?} {name}");
            }
            assert_eq!(rig.side(other(primary)).requests(), 0, "{primary:?} {name}: nothing crossed to the other vendor");
            assert!(rig.side(primary).requests() >= 1, "{primary:?} {name}");
            let report = rig.router.report();
            let crossed = report.iter().find(|lane| lane.source == other(primary));
            match only {
                Some(_) => assert!(crossed.is_none(), "{report:?}"),
                None => assert_eq!(crossed.map(|lane| lane.consent), Some(false), "{report:?}"),
            }
            assert_eq!(rig.router.serving(), None);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn row_both_unavailable_gives_errors_and_probes_each_after_60_s() {
    for primary in SOURCES {
        let rig = rows(primary, &["err_503"], &["err_503"]).await;
        let asker = Arc::new(Asker::new(Arc::new(words), None));
        asker.set_remote(rig.router.clone());
        let card = Card { text: "The change is small.".into() };
        let answers = tokio::task::spawn_blocking(move || asker.ask(Use::Scope, &card, &[noul("is it ok")])).await.unwrap();
        assert_eq!(answers[0].decoded, Decoded::Unknown, "{primary:?}");
        assert_eq!(answers[0].checkpoint, "none");
        assert_eq!((rig.google.requests(), rig.jev.requests()), (1, 1));
        assert!(is_open(rig.availability(Source::Google)) && is_open(rig.availability(Source::Jev)));
        // While both are open nothing is sent; after 60 s each is probed once.
        let quiet = rig.ask(Items::new(1)).await;
        assert!(quiet.iter().all(|r| r.is_err()));
        assert_eq!((rig.google.requests(), rig.jev.requests()), (1, 1));
        rig.clock.advance(secs(61));
        let probed = rig.ask(Items::new(1)).await;
        assert!(probed.iter().all(|r| r.is_err()), "{probed:?}");
        assert_eq!((rig.google.requests(), rig.jev.requests()), (2, 2), "{primary:?}: each probed once");
    }
}

// ---- one call, one source ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_goes_whole_to_one_source() {
    let limits = TransportLimits { max_items: 100, max_questions: 1000, max_tokens: 262_144 };
    let primary = scripted(
        Source::Google,
        "fake-google",
        limits,
        Box::new(|_, call| {
            if call.cards.iter().any(|c| c == "card-500") {
                Err(TransportError::Server { status: 503 })
            } else {
                Ok(0.95)
            }
        }),
    );
    let rig = Rig::new(Setup::new(SourcePref::Google), primary, answering(Source::Jev, 0.05));
    let answers = rig.ask(Items::new(1000)).await;
    assert_eq!(answers.len(), 1000);
    for (i, answer) in answers.iter().enumerate() {
        let reply = answer.as_ref().unwrap_or_else(|e| panic!("item {i}: {e:?}"));
        assert_eq!(reply.provider, "openrouter", "item {i}");
        assert_eq!(reply.model, "fake-jev", "item {i}");
        assert_eq!(reply.answers[0].probabilities, vec![0.05], "item {i}: the other source's answer only");
        assert_eq!(reply.answers[0].checkpoint, "fake-jev");
    }
    assert!(rig.google.requests() >= 2, "some groups went to the primary first");
    let sent: Vec<String> = rig.jev.calls().into_iter().flat_map(|c| c.cards).collect();
    let mut once = sent.clone();
    once.sort();
    once.dedup();
    assert_eq!((sent.len(), once.len()), (1000, 1000), "every item went to the other source exactly once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsure_answers_are_not_re_asked() {
    for primary in SOURCES {
        let rig = place(Setup::new(pref_of(primary)), primary, answering(primary, 0.5), answering(other(primary), 0.95));
        let answers = rig.ask(Items::new(2)).await;
        for answer in &answers {
            assert_eq!(decoded(answer), Decoded::Unknown, "{primary:?}");
            assert_eq!(provider_of_reply(answer), provider_of(primary));
        }
        assert_eq!(rig.side(other(primary)).requests(), 0, "the other source got no request for it");
        assert_eq!(rig.side(primary).requests(), 1);
    }
}

#[test]
fn primary_for_table() {
    use Source::{Google, Jev};
    let both = [Google, Jev];
    assert_eq!(GATING, [Use::ShellRisk, Use::OverrideIntent, Use::Scope, Use::Contradiction, Use::Requirement]);
    assert!(MEASURED.is_empty());
    // Nothing available, and one source available.
    assert_eq!(primary_for(Use::Scope, SourcePref::Auto, &[]), None);
    for pref in [SourcePref::Auto, SourcePref::Google, SourcePref::Jev] {
        assert_eq!(primary_for(Use::Scope, pref, &[Google]), Some(Google));
        assert_eq!(primary_for(Use::Narration, pref, &[Jev]), Some(Jev));
    }
    // An explicit source wins for every use while it is available; else the other.
    for use_ in GATING.into_iter().chain([Use::Narration, Use::Difficulty]) {
        assert_eq!(primary_for(use_, SourcePref::Google, &both), Some(Google));
        assert_eq!(primary_for(use_, SourcePref::Jev, &both), Some(Jev));
        assert_eq!(primary_for(use_, SourcePref::Google, &[Jev]), Some(Jev));
        assert_eq!(primary_for(use_, SourcePref::Jev, &[Google]), Some(Google));
    }
    // Auto: the five gating uses go to Jev, every other use to Google, with no measured row.
    for use_ in GATING {
        assert_eq!(primary_for(use_, SourcePref::Auto, &both), Some(Jev), "{use_:?}");
        assert_eq!(primary_for(use_, SourcePref::Auto, &[Google]), Some(Google));
    }
    for use_ in [Use::Narration, Use::Difficulty, Use::MemoryCompile, Use::GitKind] {
        assert_eq!(primary_for(use_, SourcePref::Auto, &both), Some(Google), "{use_:?}");
        assert_eq!(primary_for(use_, SourcePref::Auto, &[Jev]), Some(Jev));
    }
    // A measured row wins over the gating table under Auto, when its source is available.
    let measured = [(Use::Scope, Google), (Use::Narration, Jev)];
    assert_eq!(primary_with(&measured, Use::Scope, SourcePref::Auto, &both), Some(Google));
    assert_eq!(primary_with(&measured, Use::Narration, SourcePref::Auto, &both), Some(Jev));
    assert_eq!(primary_with(&measured, Use::Scope, SourcePref::Auto, &[Jev]), Some(Jev));
    assert_eq!(primary_with(&measured, Use::Requirement, SourcePref::Auto, &both), Some(Jev));
    assert_eq!(primary_with(&measured, Use::Scope, SourcePref::Jev, &both), Some(Jev));
    assert_eq!(primary_with(&[], Use::Scope, SourcePref::Auto, &both), Some(Jev));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_texts_and_once_per_change() {
    for primary in SOURCES {
        let (name, rest) = (primary.as_str(), other(primary).as_str());
        let rig = rows(primary, &["ok", "err_503", "ok"], &["ok"]).await;
        rig.ask(Items::new(1)).await;
        assert_eq!(rig.notices(), vec![format!("decisions: {name}")], "the first call served");
        rig.ask(Items::new(1)).await;
        let switched = format!("decisions: {rest} ({name} unavailable: 503)");
        assert_eq!(rig.notices(), vec![format!("decisions: {name}"), switched.clone()]);
        // The same lane again raises nothing.
        rig.ask(Items::new(1)).await;
        assert_eq!(rig.notices().len(), 2, "{:?}", rig.notices());
        // A probe that succeeds on the lane that had failed.
        rig.clock.advance(secs(61));
        rig.ask(Items::new(1)).await;
        let back = format!("decisions: {name} (available again)");
        assert_eq!(rig.notices(), vec![format!("decisions: {name}"), switched, back]);
        rig.ask(Items::new(1)).await;
        assert_eq!(rig.notices().len(), 3, "{:?}", rig.notices());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_hits_send_nothing() {
    let cache = Arc::new(MapCache::default());
    let (ok, safe) = (noul("is it ok"), noul("is it safe"));
    let cards = [Card { text: "card-0".into() }, Card { text: "card-1".into() }];
    cache.put(Source::Google, "fake-google", &cards[0], &ok, vec![0.95]);
    cache.put(Source::Google, "fake-google", &cards[1], &ok, vec![0.95]);
    let mut setup = Setup::new(SourcePref::Google);
    setup.cache = Some(cache);
    let rig = Rig::new(setup, answering(Source::Google, 0.05), answering(Source::Jev, 0.05));
    let rows = vec![
        ("card-0".to_string(), vec![ok.clone()]),
        ("card-1".to_string(), vec![ok.clone(), safe.clone()]),
        ("card-2".to_string(), vec![ok.clone()]),
    ];
    let answers = rig.ask(Items::from(rows)).await;
    let first = answers[0].as_ref().unwrap();
    assert!(first.answers[0].cached, "a fully cached item is answered from the cache");
    assert_eq!(first.answers[0].decoded, Decoded::Noul(true));
    for item in &answers[1..] {
        assert!(item.as_ref().unwrap().answers.iter().all(|a| !a.cached), "an item that is not fully cached is sent whole");
    }
    let calls = rig.google.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].cards, vec!["card-1".to_string(), "card-2".to_string()]);
    assert_eq!(calls[0].questions, 3, "the cached question of the half-cached item is sent again");
    // A call of only cached items sends nothing.
    let again = rig.ask(Items::from(vec![("card-0".to_string(), vec![ok])])).await;
    assert!(again[0].as_ref().unwrap().answers[0].cached);
    assert_eq!(rig.google.requests(), 1);
    assert_eq!(rig.log.rows().len(), 1, "one wire request in all");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_log_has_one_row_per_wire_request() {
    for primary in SOURCES {
        let rig = rows(primary, &["err_429_short", "ok"], &["ok"]).await;
        rig.ask(Items::new(1)).await;
        assert_eq!(
            rig.log.rows(),
            vec![(primary, RequestStatus::RateLimited, 1), (primary, RequestStatus::Ok, 1)],
            "{primary:?}"
        );
        let rig = rows(primary, &["err_503"], &["ok"]).await;
        rig.ask(Items::new(1)).await;
        assert_eq!(
            rig.log.rows(),
            vec![(primary, RequestStatus::Error, 1), (other(primary), RequestStatus::Ok, 1)],
            "{primary:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_source_bands_decode_differently() {
    let bands: Arc<dyn Fn(Source) -> (f32, f32) + Send + Sync> = Arc::new(|source| match source {
        Source::Google => (0.30, 0.90),
        Source::Jev => (0.20, 0.40),
    });
    let mut decoded_by = Vec::new();
    for primary in SOURCES {
        let mut setup = Setup::new(pref_of(primary));
        setup.bands = bands.clone();
        let rig = place(setup, primary, answering(primary, 0.5), answering(other(primary), 0.5));
        let answers = rig.ask(Items::new(1)).await;
        decoded_by.push((primary, decoded(&answers[0])));
    }
    assert_eq!(decoded_by, vec![(Source::Google, Decoded::Unknown), (Source::Jev, Decoded::Noul(true))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_state_holds_the_router() {
    let rig = Rig::new(Setup::new(SourcePref::Google), answering(Source::Google, 0.95), answering(Source::Jev, 0.95));
    rig.ask(Items::new(1)).await;
    let state = SourceState::default();
    assert!(state.router().is_none());
    assert!(state.report().is_empty());
    assert_eq!(state.serving(), None);
    state.set_router(Some(rig.router.clone()));
    assert!(Arc::ptr_eq(&state.router().unwrap(), &rig.router));
    assert_eq!(state.report(), rig.router.report());
    assert_eq!(state.serving(), rig.router.serving());
    assert_eq!(state.serving(), Some(Source::Google));
    state.set_router(None);
    assert!(state.router().is_none());
    assert!(state.report().is_empty());
    assert_eq!(state.serving(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_lists_lanes_and_calibrated_uses() {
    let rig = Rig::new(Setup::new(SourcePref::Jev), answering(Source::Google, 0.95), answering(Source::Jev, 0.95));
    assert_eq!(CALIBRATED.len(), GATING.len());
    assert!(CALIBRATED.iter().all(|(source, use_)| *source == Source::Jev && GATING.contains(use_)));
    rig.lane(Source::Google).open(rig.clock.now(), secs(60), "503");
    let report = rig.router.report();
    assert_eq!(report.len(), 2, "{report:?}");
    let google = report.iter().find(|l| l.source == Source::Google).unwrap();
    assert_eq!((google.provider.as_str(), google.model.as_str(), google.consent), ("google", "fake-google", true));
    assert_eq!(google.state, LaneReportState::Open { reason: "503".into() });
    assert!(google.calibrated.is_empty(), "{google:?}");
    let jev = report.iter().find(|l| l.source == Source::Jev).unwrap();
    assert_eq!((jev.provider.as_str(), jev.model.as_str(), jev.consent), ("openrouter", "fake-jev", true));
    assert_eq!(jev.state, LaneReportState::Closed);
    assert_eq!(jev.calibrated, GATING.to_vec());
    rig.clock.advance(secs(61));
    let later = rig.router.report();
    assert_eq!(later.iter().find(|l| l.source == Source::Google).unwrap().state, LaneReportState::Probe);
}
