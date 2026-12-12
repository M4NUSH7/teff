//! `teff doctor` reports each decision source (configured, consent, calibrated uses, one-day rate-limited share); the panel names the active source.

use std::sync::Arc;
use std::time::{Duration, Instant};

use teff_core::commands::Registry;
use teff_core::config::TeffHome;
use teff_core::gate::store::{RequestStatus, record_request};
use teff_core::judge_avail::Lane;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_router::{LaneInfo, RequestLog, RouterCfg, SourcePref, SourceRouter};
use teff_core::judge_source::{Deps, DepsFn, SourceState};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, test_home};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeRequest};
use teff_gate::protocol::{Card, Kind, Question};
use teff_provider::Secret;
use teff_provider::keys::{KeyStore, KeyVault, Stored};

use crate::cmd::doctor::{CheckResult, CheckStatus, DoctorContext, JudgeCheck};
use crate::commands_decision::DecisionSource;

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

const KEY: &str = "fixture-key-07b-must-never-appear";
const NO_SOURCE: &str = "no source in use: rules and fallbacks answer; nothing leaves this machine";
const CONSENT_BOTH: &str = "[judge.consent]\ngoogle=true\njev=true\n";
const CONSENT_JEV: &str = "[judge.consent]\njev=true\n";
const CONSENT_GOOGLE: &str = "[judge.consent]\ngoogle=true\n";
const MODE_OFF: &str = "[judge]\nmode='off'\n[judge.consent]\ngoogle=true\njev=true\n";
const NO_KEYS: &[&str] = &[];
const GOOGLE_KEY: &[&str] = &["google"];
const JEV_KEY: &[&str] = &["openrouter"];
const BOTH_KEYS: &[&str] = &["google", "openrouter"];
const EXPLICIT_JUDGE: &str = r#"{"roles":{"judge":["openrouter/typesafe/jev-1.14"]}}"#;

struct Fixture {
    _temp: tempfile::TempDir,
    ctx: DoctorContext,
}

fn fixture(config: &str) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    std::fs::create_dir_all(home.root()).unwrap();
    let launch = temp.path().join("project");
    std::fs::create_dir_all(&launch).unwrap();
    std::fs::write(home.config_toml(), config).unwrap();
    Fixture { _temp: temp, ctx: DoctorContext { home, launch, deep: false } }
}

/// The judge check with a key present for each provider id in `keys`.
fn run(f: &Fixture, keys: &[&str]) -> Vec<CheckResult> {
    JudgeCheck.check_with(&f.ctx, &|entry| keys.contains(&entry.id.as_str()))
}

/// `limited` of `total` requests of `source` rate-limited, written to the project's database.
fn seed_requests(f: &Fixture, source: Source, limited: usize, total: usize) {
    let project = teff_store::project::discover(&f.ctx.launch).unwrap();
    let library = teff_store::Library::open(&f.ctx.home).unwrap();
    let folder = library.touch(&project).unwrap();
    let db = teff_store::Db::open(&folder.join("teff.db")).unwrap();
    for i in 0..total {
        let status = if i < limited { RequestStatus::RateLimited } else { RequestStatus::Ok };
        record_request(&db, source, status, 1);
    }
    db.flush().unwrap();
}

fn details(results: &[CheckResult]) -> Vec<String> {
    results.iter().map(|r| format!("{} {} {}", r.status, r.name, r.detail)).collect()
}

fn line<'a>(results: &'a [CheckResult], start: &str) -> &'a CheckResult {
    results
        .iter()
        .find(|r| r.detail.starts_with(start))
        .unwrap_or_else(|| panic!("no `{start}` line in {:?}", details(results)))
}

fn has_line(results: &[CheckResult], status: CheckStatus, detail: &str) -> bool {
    results.iter().any(|r| r.status == status && r.detail == detail)
}

#[test]
fn t44_07b_no_keys_reports_both_sources_not_configured() {
    let f = fixture("");
    let results = run(&f, NO_KEYS);
    let google = line(&results, "google: not configured");
    let jev = line(&results, "jev: not configured");
    assert_eq!((google.status, jev.status), (CheckStatus::Ok, CheckStatus::Ok), "{:?}", details(&results));
    let at = |text: &str| results.iter().position(|r| r.detail.starts_with(text)).unwrap();
    assert!(at("google: ") < at("jev: "), "the rows come in the order Google, Jev");
    assert!(has_line(&results, CheckStatus::Ok, NO_SOURCE), "{:?}", details(&results));
}

#[test]
fn t44_07b_google_key_without_consent_warns() {
    let f = fixture("");
    let results = run(&f, GOOGLE_KEY);
    let google = line(&results, "google: configured");
    assert_eq!(google.status, CheckStatus::Warn, "{:?}", details(&results));
    assert!(google.detail.contains("consent no"), "{}", google.detail);
    assert!(google.detail.contains("teff config judge.consent.google true"), "{}", google.detail);
    assert_eq!(line(&results, "jev: not configured").status, CheckStatus::Ok);
    assert!(has_line(&results, CheckStatus::Ok, NO_SOURCE), "{:?}", details(&results));
}

#[test]
fn t44_07b_consented_jev_with_requests_reports_the_share() {
    let f = fixture(CONSENT_JEV);
    seed_requests(&f, Source::Jev, 3, 40);
    let results = run(&f, JEV_KEY);
    let jev = line(&results, "jev: configured");
    assert_eq!(jev.status, CheckStatus::Ok, "{:?}", details(&results));
    assert!(jev.detail.contains("consent yes"), "{}", jev.detail);
    assert!(jev.detail.contains("rate-limited 8% of 40 requests in the last day"), "{}", jev.detail);
    assert!(
        jev.detail.contains("calibrated for ShellRisk, OverrideIntent, Scope, Contradiction, Requirement"),
        "{}",
        jev.detail
    );
    let leave = results.iter().find(|r| r.detail.starts_with("cards leave this machine for"));
    assert_eq!(leave.map(|r| (r.status, r.detail.as_str())), Some((CheckStatus::Ok, "cards leave this machine for Jev")));
}

#[test]
fn t44_07b_high_share_warns() {
    for (limited, total, expected) in [(12, 20, CheckStatus::Warn), (12, 19, CheckStatus::Ok)] {
        let f = fixture(CONSENT_JEV);
        seed_requests(&f, Source::Jev, limited, total);
        let results = run(&f, JEV_KEY);
        assert_eq!(line(&results, "jev: configured").status, expected, "{limited} of {total}: {:?}", details(&results));
    }
}

#[test]
fn t44_07b_mode_off_says_so() {
    let f = fixture(MODE_OFF);
    let results = run(&f, BOTH_KEYS);
    assert!(
        has_line(&results, CheckStatus::Ok, "judge off: rules and fallbacks answer; nothing leaves this machine"),
        "{:?}",
        details(&results)
    );
    line(&results, "google: configured");
    line(&results, "jev: configured");
    assert!(!results.iter().any(|r| r.detail.starts_with("cards leave this machine")), "{:?}", details(&results));
}

#[test]
fn t44_07b_no_local_only_text_and_no_tier_words() {
    let busy = fixture(CONSENT_JEV);
    seed_requests(&busy, Source::Jev, 12, 20);
    let cases: [(Fixture, &'static [&'static str]); 4] = [
        (fixture(""), NO_KEYS),
        (fixture(CONSENT_GOOGLE), GOOGLE_KEY),
        (busy, JEV_KEY),
        (fixture(MODE_OFF), BOTH_KEYS),
    ];
    for (f, keys) in &cases {
        let text = details(&run(f, keys)).join("\n").to_lowercase();
        for word in ["local only", "local.judge", "laya", "free tier", "paid tier", "tier"] {
            assert!(!text.contains(word), "`{word}` in\n{text}");
        }
    }
}

#[test]
fn t44_07b_no_key_text_in_output() {
    let tag = teff_provider::keys::tag(&Secret::new(KEY));
    for (config, keys) in [(CONSENT_BOTH, BOTH_KEYS), ("", NO_KEYS)] {
        let f = fixture(config);
        let text = details(&run(&f, keys)).join("\n");
        assert!(!text.contains(KEY) && !text.contains(&tag), "{text}");
        assert!(text.contains("google:") && text.contains("jev:"), "the rows are listed: {text}");
    }
}

#[test]
fn t44_07b_invalid_redact_pattern_line_is_kept() {
    let f = fixture("[judge]\nredact=['(']\n");
    let results = run(&f, NO_KEYS);
    let failure = results.iter().find(|r| r.status == CheckStatus::Fail).expect("a failure line");
    assert!(failure.detail.contains("invalid judge.redact pattern 1"), "{}", failure.detail);
}

// ---- the /providers-decisions panel ----

struct Fake {
    source: Source,
    outcome: Result<f32, TransportError>,
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        self.source
    }

    fn model(&self) -> &str {
        "fake"
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        let result = self.outcome.clone().map(|p| TransportReply {
            model: "fake".into(),
            answers: reqs.iter().map(|r| r.questions.iter().map(|_| Some(vec![p])).collect()).collect(),
            usage: None,
        });
        Box::pin(async move { result })
    }
}

struct NoLog;

impl RequestLog for NoLog {
    fn record(&self, _source: Source, _status: RequestStatus, _questions: u32) {}
}

/// A Jev router whose Google lane answered 503 on the first call, so Jev is serving.
async fn jev_serving_google_open() -> Arc<SourceRouter> {
    let lane = |source: Source, outcome: Result<f32, TransportError>, provider: &str| LaneInfo {
        lane: Arc::new(Lane::new(Arc::new(Fake { source, outcome }), 4)),
        provider: provider.into(),
        key_tag: "aaaa".into(),
    };
    let cfg = RouterCfg {
        pref: SourcePref::Google,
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
    let lanes = vec![
        lane(Source::Google, Err(TransportError::Server { status: 503 }), "google"),
        lane(Source::Jev, Ok(0.95), "openrouter"),
    ];
    let router = Arc::new(SourceRouter::new(
        cfg,
        lanes,
        Arc::new(|_| true),
        None,
        Arc::new(NoLog),
        Arc::new(|_| {}),
        tokio::runtime::Handle::current(),
    ));
    let asked = router.clone();
    tokio::task::spawn_blocking(move || {
        let card = Card { text: "card one".into() };
        let questions = vec![Question { kind: Kind::Noul, text: "is it ok".into(), options: vec!["unsafe".into(), "safe".into()] }];
        let reqs = [JudgeRequest { use_: Use::Scope, card: &card, questions: &questions, context: None }];
        let mut answers = asked.ask_batch(&reqs);
        assert!(answers.remove(0).is_ok());
    })
    .await
    .unwrap();
    assert_eq!(router.serving(), Some(Source::Jev));
    router
}

/// A vault with no keys, so the panel reads nothing from the machine's stores.
struct EmptyVault;

impl KeyStore for EmptyVault {
    fn get(&self, _provider: &str) -> Option<String> {
        None
    }
}

impl KeyVault for EmptyVault {
    fn set(&self, _provider: &str, _key: &Secret) -> Result<Stored, String> {
        Err("read only".into())
    }

    fn delete(&self, _provider: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn stored_ids(&self) -> Vec<String> {
        Vec::new()
    }
}

async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(Duration::from_secs(60), front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

/// Everything `/providers-decisions` printed: text lines, the menu title, footer and cells.
async fn panel_text(router: Option<Arc<SourceRouter>>) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = TeffHome::at(test_home(&root));
    std::fs::create_dir_all(home.root()).unwrap();
    std::fs::write(home.config_toml(), CONSENT_BOTH).unwrap();
    // An explicit judge list keeps the session from starting a probe of its own.
    std::fs::write(home.workflow_json(), EXPLICIT_JUDGE).unwrap();
    let state = Arc::new(SourceState::default());
    state.set_router(router);
    let deps: DepsFn = {
        let home = home.clone();
        Arc::new(move || {
            let mut deps = Deps::real(&home);
            deps.key = Arc::new(|_| None);
            deps
        })
    };
    let launch = root.clone();
    let (mut front, _handle) = engine_with(&root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.put(state);
        let registry = b.get::<Registry>().expect("the registry");
        registry.register(Arc::new(DecisionSource::new(home, launch, Arc::new(EmptyVault), Arc::new(|_| None), deps)));
    });
    loop {
        if matches!(next(&mut front).await, Event::CommandList { .. }) {
            break;
        }
    }
    for name in ["providers-decisions", "zz-sentinel"] {
        front.ops.send(Op::SlashCommand { name: name.into(), args: String::new() }).await.unwrap();
    }
    let mut lines = Vec::new();
    loop {
        match next(&mut front).await {
            Event::Error { message } if message.contains("zz-sentinel") => break,
            Event::Text { text, .. } => lines.push(text),
            Event::Menu { title, footer, rows, .. } => {
                lines.push(title);
                lines.extend(footer);
                lines.extend(rows.into_iter().flat_map(|row| row.cells));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t44_07b_providers_panel_names_the_active_source() {
    let served = panel_text(Some(jev_serving_google_open().await)).await;
    assert!(served.contains("Active source: jev (google unavailable: 503)"), "{served}");
    let none = panel_text(None).await;
    assert!(none.contains("Active source: none (rules and fallbacks answer)"), "{none}");
}
