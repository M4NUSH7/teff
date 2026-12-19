use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::gate::DecisionSink;
use teff_core::gate::store::RequestStatus;
use teff_core::gate::view::judge::{LaneState, set_retry, source_rows};
use teff_core::judge_avail::Lane;
use teff_core::judge_discover::PickFn;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_router::{LaneInfo, LaneReportState, RequestLog, RouterCfg, SourcePref, SourceRouter};
use teff_core::judge_source::{self, Deps, SourceState, activate, jev_configured};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeRequest;
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::ListFile;
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Registry, Secret};
use teff_store::Db;

type Keys = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

fn keys_for(ids: &'static [&'static str]) -> Keys {
    Arc::new(move |entry| ids.contains(&entry.id.as_str()).then(|| Secret::new(format!("secret-{}", entry.id))))
}

fn catalogue(entries: &[(&str, &str, &str, bool)]) -> Catalogue {
    let providers: Vec<Value> = entries
        .iter()
        .map(|(id, base, format, local)| {
            json!({
                "id": id, "name": id, "base_url": base, "key_env": [format!("{}_KEY", id.to_uppercase())],
                "format": format, "local": local, "models": []
            })
        })
        .collect();
    serde_json::from_value(json!({"source": "fixture", "providers": providers})).unwrap()
}

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    }
}

/// The highest `<family>[-<digits.dots>]` or `-latest` id of the list.
fn fake_pick() -> PickFn {
    Arc::new(|family: Family, entries: &[ListEntry]| -> Option<Picked> {
        entries
            .iter()
            .filter_map(|e| {
                let tail = e.id.rsplit('/').next()?.to_ascii_lowercase();
                let tail = tail.strip_prefix(family.as_str())?;
                let version = match tail {
                    "" | "-latest" => "",
                    t => t.strip_prefix('-').filter(|v| v.split('.').all(|p| p.parse::<u32>().is_ok()))?,
                };
                Some(Picked { id: e.id.clone(), family, version: version.to_string(), alias: tail == "-latest" })
            })
            .max_by_key(|p| p.version.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
    })
}

/// The cached model list of each provider the picks read.
fn write_lists(cache_dir: &std::path::Path) {
    for (id, model) in [("google", "gemini-decision-1")] {
        let file = ListFile { fetched_at: 1, models: vec![model.to_string()] };
        teff_provider::model_list::write(cache_dir, id, &file).unwrap();
    }
}

fn deps(tmp: &tempfile::TempDir, catalogue: Catalogue, keys: Keys) -> Deps {
    write_lists(&tmp.path().join("cache"));
    Deps {
        catalogue,
        caps: CapabilityFile::default(),
        data: DecisionsData::default(),
        cache_dir: tmp.path().join("cache"),
        key: keys,
        row_key: Arc::new(|_| None),
        pick: fake_pick(),
        now: Arc::new(|| 1_000_000),
    }
}

fn none_yet(_: Source) -> (u64, u64) {
    (0, 0)
}

// ---- B1: a re-check that builds no router clears the asker ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recheck_without_a_lane_clears_the_asker() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
    let sink = Arc::new(DecisionSink::new(db));
    let ask = Arc::new(Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), Some(sink.clone())));
    let state = SourceState::default();
    let settings = settings();
    let google = catalogue(&[("google", "http://127.0.0.1:1", "gemini", false)]);

    let with_key = deps(&tmp, google.clone(), keys_for(&["google"]));
    assert!(activate(&ask, &settings, None, &with_key, &sink, Some(&state)));
    assert!(ask.has_remote(), "a router with a lane is on the asker");
    assert!(state.router().is_some());

    let without_key = deps(&tmp, google, keys_for(&[]));
    assert!(!activate(&ask, &settings, None, &without_key, &sink, Some(&state)));
    assert!(!ask.has_remote(), "the old router is gone from the asker");
    assert!(state.router().is_none(), "and from the state");
    assert!(state.report().is_empty());
}

// ---- B2: an open lane shows its remaining cooldown ----

struct OkJev;

impl DecisionTransport for OkJev {
    fn source(&self) -> Source {
        Source::Jev
    }

    fn model(&self) -> &str {
        "fake-jev"
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        let answers = reqs.iter().map(|r| r.questions.iter().map(|_| Some(vec![0.95_f32])).collect()).collect();
        Box::pin(async move { Ok(TransportReply { model: "fake-jev".into(), answers, usage: None }) })
    }
}

struct NoLog;

impl RequestLog for NoLog {
    fn record(&self, _source: Source, _status: RequestStatus, _questions: u32) {}
}

fn router_over(lane: Arc<Lane>) -> SourceRouter {
    let cfg = RouterCfg {
        pref: SourcePref::Auto,
        dispatch: DispatchCfg {
            single_timeout: Duration::from_secs(5),
            batch_timeout: Duration::from_secs(5),
            cooldown: Duration::from_secs(60),
            count: Arc::new(|text| text.split_whitespace().count()),
            sleep: Arc::new(|wait: Duration| -> BoxFuture<'static, ()> { Box::pin(tokio::time::sleep(wait)) }),
        },
        bands: Arc::new(|_| (0.30, 0.90)),
        max_card_tokens: 800,
        now: Arc::new(Instant::now),
    };
    let info = LaneInfo { lane, provider: "openrouter".into(), key_tag: "aaaa".into() };
    SourceRouter::new(
        cfg,
        vec![info],
        None,
        Arc::new(NoLog),
        Arc::new(|_| {}),
        tokio::runtime::Handle::current(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_lane_reports_its_cooldown() {
    let lane = Arc::new(Lane::new(Arc::new(OkJev), 4));
    let router = router_over(lane.clone());
    assert_eq!(router.retry_in_s(Source::Jev), None, "a closed lane has no cooldown");

    lane.open(Instant::now(), Duration::from_secs(60), "rate limited");
    let left = router.retry_in_s(Source::Jev).expect("an open lane has a cooldown");
    assert!((1..=60).contains(&left), "{left}");
    assert_eq!(router.retry_in_s(Source::Google), None, "a source with no lane has none");

    let mut rows = source_rows(&router.report(), None, &none_yet);
    assert!(matches!(rows[1].state, LaneState::Open { retry_in_s: 0, .. }), "source_rows leaves the seconds to the caller");
    set_retry(&mut rows, &|source| router.retry_in_s(source));
    match &rows[1].state {
        LaneState::Open { retry_in_s, .. } => assert!((1..=60).contains(retry_in_s), "{retry_in_s}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(rows[0].state, LaneState::NotConfigured);
    assert!(matches!(router.report()[0].state, LaneReportState::Open { .. }));
}

// ---- B5: doctor and the session agree on which Jev providers are configured ----

#[tokio::test]
async fn local_decisions_provider_counts_for_doctor_and_session() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = settings();
    let catalogue = catalogue(&[("loc", "http://127.0.0.1:1", "decisions", true)]);
    let registry = Registry::from_catalogue(&catalogue, &teff_core::providers::provider_settings(&settings.config)).unwrap();

    assert!(jev_configured(&registry, &|entry| entry.id == "loc"), "a local decisions provider with a key is configured");
    assert!(!jev_configured(&registry, &|_| false), "without a key it is not");

    let deps = deps(&tmp, catalogue, keys_for(&["loc"]));
    let inputs = deps.inputs(&settings, None, true);
    let resolution = judge_source::resolve(&inputs).await;
    assert!(resolution.tried.iter().any(|t| t.provider == "loc"), "the session lists it: {:?}", resolution.tried);
}
