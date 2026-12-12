#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use commands_common::{Env, command, errors, findings, start};
use futures_util::future::BoxFuture;
use teff_core::gate::store::RequestStatus;
use teff_core::gate::view::judge::{
    LaneState, SourceRow, decisions_line, row_text, source_change_text, source_rows,
};
use teff_core::judge_avail::Lane;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_router::{LaneInfo, LaneReport, LaneReportState, RequestLog, RouterCfg, SourcePref, SourceRouter};
use teff_core::judge_source::SourceState;
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeRequest};
use teff_gate::protocol::{Card, Kind, Question};

const CALIBRATED: [Use; 5] = [
    Use::ShellRisk,
    Use::OverrideIntent,
    Use::Scope,
    Use::Contradiction,
    Use::Requirement,
];

fn row(source: Source, state: LaneState, serving: bool) -> SourceRow {
    SourceRow {
        source,
        configured: state != LaneState::NotConfigured,
        consent: !matches!(state, LaneState::NotConfigured | LaneState::NoConsent),
        state,
        serving,
        calibrated: Vec::new(),
        rate_limited: 0,
        requests: 0,
    }
}

fn open(reason: &str, retry_in_s: u64) -> LaneState {
    LaneState::Open { reason: reason.into(), retry_in_s }
}

fn lane(source: Source, state: LaneReportState, calibrated: Vec<Use>) -> LaneReport {
    LaneReport {
        source,
        provider: source.as_str().into(),
        model: "model".into(),
        consent: true,
        state,
        calibrated,
    }
}

fn none_yet(_: Source) -> (u64, u64) {
    (0, 0)
}

#[test]
fn rows_are_always_google_then_jev() {
    let jev = || lane(Source::Jev, LaneReportState::Closed, vec![Use::ShellRisk, Use::Scope]);
    let google = || lane(Source::Google, LaneReportState::Closed, Vec::new());
    for report in [vec![], vec![jev()], vec![google()], vec![jev(), google()], vec![google(), jev()]] {
        let rows = source_rows(&report, None, &|_| true, &none_yet);
        let order: Vec<Source> = rows.iter().map(|r| r.source).collect();
        assert_eq!(order, [Source::Google, Source::Jev], "{} lanes in the report", report.len());
    }
    let shares = |source: Source| if source == Source::Jev { (3, 40) } else { (0, 0) };
    let rows = source_rows(&[google(), jev()], Some(Source::Jev), &|_| true, &shares);
    assert_eq!((rows[0].serving, rows[1].serving), (false, true));
    assert_eq!((rows[1].rate_limited, rows[1].requests), (3, 40));
    assert_eq!((rows[0].rate_limited, rows[0].requests), (0, 0));
    assert_eq!(rows[1].calibrated, [Use::ShellRisk, Use::Scope]);
    assert_eq!((rows[0].state.clone(), rows[1].state.clone()), (LaneState::Ok, LaneState::Ok));
}

#[test]
fn not_configured_and_no_consent_states() {
    let jev = lane(Source::Jev, LaneReportState::Closed, Vec::new());
    let only_google = |source: Source| source == Source::Google;
    let rows = source_rows(std::slice::from_ref(&jev), None, &only_google, &none_yet);
    assert_eq!(rows[0].state, LaneState::NotConfigured);
    assert!(!rows[0].configured);
    assert_eq!(rows[1].state, LaneState::NoConsent);
    assert!(rows[1].configured && !rows[1].consent);

    let probing = lane(Source::Jev, LaneReportState::Probe, Vec::new());
    let rows = source_rows(&[probing], None, &|_| true, &none_yet);
    assert_eq!(rows[1].state, LaneState::Probe);
    let down = lane(Source::Jev, LaneReportState::Open { reason: "503".into() }, Vec::new());
    let rows = source_rows(&[down], None, &|_| true, &none_yet);
    assert!(matches!(&rows[1].state, LaneState::Open { reason, .. } if reason == "503"), "{:?}", rows[1].state);
}

#[test]
fn open_lane_shows_reason_and_seconds() {
    let google = row(Source::Google, LaneState::NotConfigured, false);
    let line = decisions_line(&[google.clone(), row(Source::Jev, open("503", 41), false)]).unwrap();
    assert!(line.contains("jev: unavailable (503), probe in 41 s"), "{line}");
    let line = decisions_line(&[google, row(Source::Jev, open("503", 0), false)]).unwrap();
    assert!(line.contains("jev: unavailable (503), probe in 1 s"), "{line}");
    assert!(!line.contains("probe in 0 s"), "{line}");
}

#[test]
fn decisions_line_exact_texts() {
    let none = row(Source::Google, LaneState::NotConfigured, false);
    let line = decisions_line(&[none.clone(), row(Source::Jev, LaneState::Ok, true)]);
    assert_eq!(line.as_deref(), Some("decisions   active: jev   jev: ok"));

    let line = decisions_line(&[row(Source::Google, LaneState::Ok, true), row(Source::Jev, open("503", 41), false)]);
    assert_eq!(
        line.as_deref(),
        Some("decisions   active: google   google: ok   jev: unavailable (503), probe in 41 s")
    );

    let line = decisions_line(&[row(Source::Google, LaneState::Probe, false), row(Source::Jev, LaneState::Ok, true)]);
    assert_eq!(line.as_deref(), Some("decisions   active: jev   google: probing   jev: ok"));

    let line = decisions_line(&[row(Source::Google, open("rate limited", 12), false), row(Source::Jev, LaneState::NoConsent, false)]);
    assert_eq!(
        line.as_deref(),
        Some("decisions   active: none   google: unavailable (rate limited), probe in 12 s   jev: no consent")
    );

    assert_eq!(decisions_line(&[none, row(Source::Jev, LaneState::NotConfigured, false)]), None);
}

#[test]
fn row_text_exact_texts() {
    let jev = SourceRow {
        calibrated: CALIBRATED.to_vec(),
        rate_limited: 3,
        requests: 40,
        ..row(Source::Jev, LaneState::Ok, true)
    };
    assert_eq!(
        row_text(&jev),
        "jev: configured, consent yes, calibrated for ShellRisk, OverrideIntent, Scope, Contradiction, Requirement, rate-limited 8% of 40 requests in the last day, ok"
    );
    assert_eq!(
        row_text(&row(Source::Google, LaneState::Ok, false)),
        "google: configured, consent yes, calibrated for none, no requests in the last day, ok"
    );
    assert!(row_text(&row(Source::Google, LaneState::NotConfigured, false)).starts_with("google: not configured, consent no"));
}

#[test]
fn row_text_has_no_key_tier_or_laya() {
    let states = [
        LaneState::Ok,
        open("503", 41),
        open("key rejected", 1),
        open("rate limited", 30),
        LaneState::Probe,
        LaneState::NotConfigured,
        LaneState::NoConsent,
    ];
    for source in [Source::Google, Source::Jev] {
        for state in &states {
            for (calibrated, rate_limited, requests) in [(Vec::new(), 0, 0), (CALIBRATED.to_vec(), 12, 20)] {
                let text = row_text(&SourceRow {
                    calibrated,
                    rate_limited,
                    requests,
                    ..row(source, state.clone(), false)
                })
                .to_lowercase();
                for word in ["tier", "free", "paid", "laya"] {
                    assert!(!text.contains(word), "`{word}` in {text}");
                }
            }
        }
    }
}

#[test]
fn source_change_texts() {
    assert_eq!(
        source_change_text(Some(Source::Google), Source::Jev, Some("503")),
        "decisions: jev (google unavailable: 503)"
    );
    assert_eq!(
        source_change_text(Some(Source::Google), Source::Google, None),
        "decisions: google (available again)"
    );
    assert_eq!(source_change_text(None, Source::Google, None), "decisions: google");
}

// ---- /gate over a session state ----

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

/// A router with one Jev lane that has answered once, so it is the serving source.
async fn serving_router() -> Arc<SourceRouter> {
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
    let info = LaneInfo {
        lane: Arc::new(Lane::new(Arc::new(OkJev), 4)),
        provider: "openrouter".into(),
        key_tag: "aaaa".into(),
    };
    let router = Arc::new(SourceRouter::new(
        cfg,
        vec![info],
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_command_inserts_the_line() {
    let env = Env::new();
    let home = env.teff_home();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(home.config_toml(), "[judge]\nconsent.jev=true\n").unwrap();
    // An explicit judge list keeps the session from starting a probe of its own.
    std::fs::write(home.workflow_json(), r#"{"roles":{"judge":["openrouter/typesafe/jev-1.14"]}}"#).unwrap();
    let state = Arc::new(SourceState::default());
    state.set_router(Some(serving_router().await));
    let (mut front, _handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.put(state);
    });
    start(&mut front).await;

    let events = command(&mut front, "gate", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = findings(&events);
    let judge = lines.iter().position(|l| l.starts_with("judge   ")).expect("the judge line");
    assert_eq!(lines[judge + 1], "decisions   active: jev   jev: ok", "{lines:?}");

    let events = command(&mut front, "gate", "judge").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = findings(&events);
    let tiers = lines.iter().position(|l| l.starts_with("tiers  ")).expect("the tiers line");
    let sources = lines.iter().position(|l| l.starts_with("sources  ")).expect("the sources line");
    let session = lines.iter().position(|l| l == "this session").expect("the table");
    assert_eq!(lines[sources], "sources  active: jev   jev: ok");
    assert!(tiers < sources && sources < session, "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_command_without_router_prints_no_decisions_line() {
    let env = Env::new();
    let (mut front, _handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    for args in ["", "judge"] {
        let events = command(&mut front, "gate", args).await;
        assert!(errors(&events).is_empty(), "{events:?}");
        let lines = findings(&events);
        assert!(!lines.is_empty());
        assert!(
            !lines.iter().any(|l| l.starts_with("decisions") || l.starts_with("sources")),
            "/gate {args}: {lines:?}"
        );
    }
}
