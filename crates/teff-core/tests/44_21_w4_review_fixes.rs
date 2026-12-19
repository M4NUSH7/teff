//! The 44-W4 review fixes: router notices for skipped and failed sources, a cache-only call, and the failover notice shown by the judge cascade and the turn compiler.

mod support;
#[path = "suite/memory_support.rs"]
mod memory_support;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use serde_json::json;
use support::{FakeClock, FakeSleep};
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow};
use teff_core::facts::{FactKind, Facts};
use teff_core::gate::store::RequestStatus;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::judge_avail::Lane;
use teff_core::judge_cache::{AnswerCache, CacheKey, key_for};
use teff_core::judge_cascade::ReviewerJudge;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_router::{LaneInfo, RequestLog, RouterCfg, SourcePref, SourceRouter};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_core::memory::{ModelsCell, TurnCompiler};
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::SessionId;
use teff_core::providers::registry;
use teff_core::testing::{ScriptedProvider, Step};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, JudgeUsage, ReviewRequest, Reviewer};
use teff_gate::protocol::{Card, Kind, Question};
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret, tag};
use teff_provider::{Provider, ProviderError};

// ---- the router ----

const TAG: &str = "aaaa";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn noul(text: &str) -> Question {
    Question { kind: Kind::Noul, text: text.to_string(), options: vec!["unsafe".into(), "safe".into()] }
}

struct Items {
    cards: Vec<Card>,
    questions: Vec<Vec<Question>>,
}

impl Items {
    fn texts(texts: &[&str]) -> Items {
        Items {
            cards: texts.iter().map(|t| Card { text: (*t).to_string() }).collect(),
            questions: texts.iter().map(|_| vec![noul("is it ok")]).collect(),
        }
    }

    fn reqs(&self) -> Vec<JudgeRequest<'_>> {
        self.cards
            .iter()
            .zip(&self.questions)
            .map(|(card, questions)| JudgeRequest { use_: Use::Narration, card, questions, context: None })
            .collect()
    }
}

/// A transport that answers every question with probability `0.95`, or fails with a timeout while `down` is set.
struct Fake {
    source: Source,
    model: &'static str,
    down: Arc<AtomicBool>,
    calls: Mutex<usize>,
}

impl Fake {
    fn new(source: Source, model: &'static str, down: bool) -> Arc<Fake> {
        Arc::new(Fake { source, model, down: Arc::new(AtomicBool::new(down)), calls: Mutex::new(0) })
    }

    fn requests(&self) -> usize {
        *self.calls.lock().unwrap()
    }

    fn set_down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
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
        TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        *self.calls.lock().unwrap() += 1;
        let result = if self.down.load(Ordering::SeqCst) {
            Err(TransportError::Timeout)
        } else {
            Ok(TransportReply {
                model: self.model.to_string(),
                answers: reqs.iter().map(|r| r.questions.iter().map(|_| Some(vec![0.95])).collect()).collect(),
                usage: Some(JudgeUsage { input_tokens: 10, output_tokens: 1, cost_usd: None }),
            })
        };
        Box::pin(async move {
            tokio::task::yield_now().await;
            result
        })
    }
}

struct NoLog;

impl RequestLog for NoLog {
    fn record(&self, _source: Source, _status: RequestStatus, _questions: u32) {}
}

type CacheMap = HashMap<(Source, String, String, String), Vec<f32>>;

/// A cache over a map; a hit is what `put` stored for the same source, model, question and card.
#[derive(Default)]
struct MapCache(Mutex<CacheMap>);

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

/// Two lanes, Google first, over fake transports and a clock that moves only when a test says so.
struct Rig {
    clock: FakeClock,
    sleep: FakeSleep,
    lanes: [Arc<Lane>; 2],
    google: Arc<Fake>,
    jev: Arc<Fake>,
    cache: Option<Arc<dyn AnswerCache>>,
}

impl Rig {
    fn new(google_down: bool, cache: Option<Arc<dyn AnswerCache>>) -> Rig {
        let clock = FakeClock::new();
        let sleep = FakeSleep::with_clock(&clock);
        let google = Fake::new(Source::Google, "fake-google", google_down);
        let jev = Fake::new(Source::Jev, "fake-jev", false);
        let (g, j): (Arc<dyn DecisionTransport>, Arc<dyn DecisionTransport>) = (google.clone(), jev.clone());
        let lanes = [Arc::new(Lane::new(g, 4)), Arc::new(Lane::new(j, 4))];
        Rig { clock, sleep, lanes, google, jev, cache }
    }

    /// A router with its own state over the shared lanes, and the notices it prints.
    fn router(&self) -> (Arc<SourceRouter>, Arc<Mutex<Vec<String>>>) {
        let infos = vec![
            LaneInfo { lane: self.lanes[0].clone(), provider: "google".into(), key_tag: TAG.into() },
            LaneInfo { lane: self.lanes[1].clone(), provider: "openrouter".into(), key_tag: TAG.into() },
        ];
        let cfg = RouterCfg {
            // `auto` sends a non-gating use to Google first; a named source would have no second lane
            pref: SourcePref::Auto,
            dispatch: DispatchCfg {
                single_timeout: secs(5),
                batch_timeout: secs(5),
                cooldown: secs(60),
                count: Arc::new(|text: &str| text.split_whitespace().count()),
                sleep: self.sleep.sleep_fn(),
            },
            bands: Arc::new(|_| (0.30, 0.90)),
            max_card_tokens: 800,
            now: Arc::new(self.clock.now_fn()),
        };
        let notices = Arc::new(Mutex::new(Vec::new()));
        let sink = notices.clone();
        let router = Arc::new(SourceRouter::new(
            cfg,
            infos,
            self.cache.clone(),
            Arc::new(NoLog),
            Arc::new(move |text| sink.lock().unwrap().push(text.to_string())),
            tokio::runtime::Handle::current(),
        ));
        (router, notices)
    }
}

type Answers = Vec<Result<JudgeReply, JudgeError>>;

async fn ask(router: &Arc<SourceRouter>, cards: &[&str]) -> Answers {
    let (router, items) = (router.clone(), Items::texts(cards));
    tokio::task::spawn_blocking(move || router.ask_batch(&items.reqs())).await.unwrap()
}

fn said(notices: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    notices.lock().unwrap().clone()
}

fn provider_of(answers: &Answers) -> String {
    answers[0].as_ref().unwrap().provider.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_primary_names_the_reason() {
    let rig = Rig::new(true, None);
    // The first router meets the failure and opens the breaker; a fresh router then skips the open lane.
    let (first, _) = rig.router();
    assert_eq!(provider_of(&ask(&first, &["card-a"]).await), "openrouter");
    let tried = rig.google.requests();
    let (second, notices) = rig.router();
    assert_eq!(provider_of(&ask(&second, &["card-b"]).await), "openrouter");
    let said = said(&notices);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("google") && said[0].contains("unavailable"), "{said:?}");
    assert_eq!(rig.google.requests(), tried, "the open lane was not tried again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_source_comes_back() {
    let rig = Rig::new(true, None);
    let (first, _) = rig.router();
    ask(&first, &["card-a"]).await;
    let (second, notices) = rig.router();
    ask(&second, &["card-b"]).await;
    // The breaker closes after its cooldown and the primary answers again.
    rig.google.set_down(false);
    rig.clock.advance(secs(61));
    assert_eq!(provider_of(&ask(&second, &["card-c"]).await), "google");
    let said = said(&notices);
    assert!(said.iter().any(|n| n.contains("available again")), "{said:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_failed_then_back() {
    let rig = Rig::new(true, None);
    rig.jev.set_down(true);
    let (router, notices) = rig.router();
    let failed = ask(&router, &["card-a"]).await;
    assert!(failed[0].is_err(), "every lane failed");
    assert!(said(&notices).is_empty(), "a call that failed everywhere prints no notice");
    rig.google.set_down(false);
    rig.jev.set_down(false);
    rig.clock.advance(secs(61));
    assert_eq!(provider_of(&ask(&router, &["card-b"]).await), "google");
    let said = said(&notices);
    assert!(said.iter().any(|n| n.contains("available again")), "{said:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_only_call_says_nothing() {
    let cache = Arc::new(MapCache::default());
    let cached = Card { text: "card-cached".into() };
    cache.put(Source::Google, "fake-google", &cached, &noul("is it ok"), vec![0.95]);
    let rig = Rig::new(true, Some(cache));
    let (router, notices) = rig.router();
    // A sent call fails on Google and is served by Jev: Google is unavailable now.
    assert_eq!(provider_of(&ask(&router, &["card-a"]).await), "openrouter");
    assert_eq!(said(&notices).len(), 1, "{:?}", said(&notices));
    // After the cooldown a call of only cached items is answered without contacting Google.
    rig.clock.advance(secs(61));
    let before = rig.google.requests();
    let answers = ask(&router, &["card-cached"]).await;
    assert!(answers[0].as_ref().unwrap().answers[0].cached);
    assert_eq!(rig.google.requests(), before, "the cache answered, nothing was sent");
    assert_eq!(said(&notices).len(), 1, "a cache-only call says nothing: {:?}", said(&notices));
    // The next call that reaches Google says it is back, once.
    rig.google.set_down(false);
    assert_eq!(provider_of(&ask(&router, &["card-b"]).await), "google");
    let back = said(&notices).iter().filter(|n| n.contains("available again")).count();
    assert_eq!(back, 1, "{:?}", said(&notices));
}

// ---- the failover notice ----

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";

/// A keychain in memory.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        self.entries.lock().unwrap().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

/// Provider `fa` with two named keys, `default` active, failover on, and a provider that plays `steps`.
fn models_failing_over(steps: Vec<Step>) -> (tempfile::TempDir, Arc<RoleModels>) {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("home").join("credentials.json");
    let vault = Arc::new(OsVault::with_keychain(credentials, Box::new(FakeKeychain::default())));
    vault.set("fa", &Secret::new(K1)).unwrap();
    vault.set_named("fa", "work", &Secret::new(K2)).unwrap();
    let mut config = Config::default();
    config.providers.insert(
        "fa".into(),
        ProviderCfg {
            base_url: Some("http://127.0.0.1:1/v1".into()),
            format: Some(WireFormat::ChatCompletions),
            key_failover: true,
            ..Default::default()
        },
    );
    let workflow: Workflow = serde_json::from_value(json!({"version": 1, "roles": {"default": ["fa/one"]}})).unwrap();
    let settings = Arc::new(Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let provider = ScriptedProvider::steps(steps);
    let state_file: PathBuf = dir.path().join("cache").join("exhausted.json");
    let models = RoleModels::from_parts(
        settings,
        registry,
        state_file,
        Arc::new(move |_e, _m, _k| Ok(Arc::new(provider.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
    .with_key_vault(vault);
    (dir, Arc::new(models))
}

fn notice() -> String {
    format!(
        "keys: fa switched to key work ({}) after a rate limit; a key on another account bills that account",
        tag(&Secret::new(K2))
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn judge_shows_failover_notice() {
    let (_dir, models) = models_failing_over(vec![Step::Fail(ProviderError::RateLimited { reset: None })]);
    let models: Arc<dyn Models> = models;
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut judge = ReviewerJudge::new(Arc::new(ModelsCell::fixed(models)), tokio::runtime::Handle::current(), None);
    let sink = seen.clone();
    judge.set_warning_handler(Arc::new(move |text| sink.lock().unwrap().push(text.to_string())));
    let judge = Arc::new(judge);
    let card = Card { text: "the plan changes the parser".into() };
    let question = noul("is the change inside the scope");
    let replies = tokio::task::spawn_blocking(move || {
        let reqs = [ReviewRequest { card: &card, question: &question, session: None }];
        judge.review_batch(&reqs)
    })
    .await
    .unwrap();
    assert!(matches!(replies[0], Err(JudgeError::RateLimited)), "{:?}", replies[0].as_ref().err());
    assert_eq!(*seen.lock().unwrap(), [notice()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compiler_records_failover_notice() {
    let (_dir, models) = models_failing_over(vec![Step::Fail(ProviderError::RateLimited { reset: None })]);
    let models: Arc<dyn Models> = models;
    let (_tmp, db) = memory_support::open_db();
    memory_support::session(&db, "s1", None, "orchestrator");
    memory_support::turn(&db, "s1", 1, "make login faster", "I cached the session lookup.");
    memory_support::decision(&db, "d1", "s1", 1, "make login faster", &[], 1);
    let facts = Arc::new(Facts::new(db.clone()));
    let compiler = TurnCompiler::new(db.clone(), facts.clone(), Arc::new(ModelsCell::fixed(models)), None)
        .with_root(_tmp.path().to_path_buf());
    let sid = SessionId("s1".into());
    // the compaction trigger runs the scribe, the turn compiler's only model call
    compiler.run(&HookEvent::PreCompact { session: sid.clone(), context_used: 0.9 }).await;
    let notices: Vec<String> = facts
        .for_session(&sid)
        .unwrap()
        .into_iter()
        .filter(|stored| stored.fact.kind == FactKind::Hook)
        .filter_map(|stored| stored.fact.detail)
        .filter_map(|detail| detail["notice"].as_str().map(str::to_string))
        .collect();
    assert_eq!(notices, [notice()]);
}
