#[path = "suite/commands_common/mod.rs"]
mod commands_common;
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use commands_common::{Env, command, finish, menu_action, menu_event, menu_rows, override_session, start};
use futures_util::future::BoxFuture;
use support::{FakeClock, FakeSleep};
use teff_core::commands::settings_index;
use teff_core::config::Target;
use teff_core::judge_avail::{Availability, Lane};
use teff_core::judge_dispatch::{DispatchCfg, LaneFailure, LaneRun, run_on_lane, run_on_lane_holding};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_gate::ask::Use;
use teff_gate::judge::JudgeRequest;
use teff_gate::protocol::{Card, Kind, Question};

const TAG: &str = "aaaa";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn consent_keys_are_written_together_or_not_at_all() {
    let env = Env::new();
    let home = env.teff_home();
    std::fs::create_dir_all(home.root()).unwrap();
    let before = "# mine\n[judge.consent]\ngoogle = false\njev = false\n";
    std::fs::write(home.config_toml(), before).unwrap();
    let read = || std::fs::read_to_string(home.config_toml()).unwrap();

    let pairs = [("judge.consent.google", "true"), ("judge.consent.jev", "maybe")];
    let refused = Target::Global.set_all(&home, &env.project(), &pairs);
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(read(), before, "a failed write changes neither key");

    let pairs = [("judge.consent.google", "true"), ("judge.consent.jev", "true")];
    Target::Global.set_all(&home, &env.project(), &pairs).unwrap();
    assert_eq!(read(), "# mine\n[judge.consent]\ngoogle = true\njev = true\n");
}

#[test]
fn both_consent_writers_use_the_one_write() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in ["src/commands/models_screen.rs", "../teff/src/cmd/judge_consent.rs"] {
        let text = std::fs::read_to_string(core.join(file)).unwrap();
        assert!(text.contains(".set_all("), "{file} writes the consent keys one at a time");
    }
}

/// Answers nothing for every card; the card `bad` gets a malformed reply.
struct Fake;

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        Source::Google
    }

    fn model(&self) -> &str {
        "fake-model"
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: 1, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        Box::pin(async move {
            if reqs.iter().any(|r| r.card.text == "bad") {
                return Err(TransportError::Malformed);
            }
            Ok(TransportReply {
                model: "fake-model".into(),
                answers: reqs.iter().map(|r| vec![None; r.questions.len()]).collect(),
                usage: None,
            })
        })
    }
}

/// A halved lane whose deadline has just passed, so a probe is due.
fn due_lane(clock: &FakeClock) -> Lane {
    let lane = Lane::new(Arc::new(Fake), 8);
    lane.open(clock.now(), secs(30), "rate limited");
    lane.halve();
    clock.advance(secs(30));
    lane
}

/// One run with one card per name; `holds_probe` hands over a probe the caller took.
async fn run(lane: &Lane, clock: &FakeClock, names: &[&str], holds_probe: bool) -> Result<LaneRun, LaneFailure> {
    let cards: Vec<Card> = names.iter().map(|n| Card { text: (*n).to_string() }).collect();
    let questions = [Question { kind: Kind::Noul, text: "is it ok".into(), options: vec!["no".into(), "yes".into()] }];
    let reqs: Vec<JudgeRequest<'_>> = cards
        .iter()
        .map(|card| JudgeRequest { use_: Use::Scope, card, questions: &questions, context: None })
        .collect();
    let cfg = DispatchCfg {
        single_timeout: secs(2),
        batch_timeout: secs(10),
        cooldown: secs(60),
        count: Arc::new(|text: &str| text.split_whitespace().count()),
        sleep: FakeSleep::new().sleep_fn(),
    };
    let now = clock.now_fn();
    if holds_probe {
        run_on_lane_holding(lane, &reqs, &cfg, &now, TAG, true).await
    } else {
        run_on_lane(lane, &reqs, &cfg, &now, TAG).await
    }
}

#[tokio::test]
async fn a_run_that_did_not_take_the_probe_never_closes_the_breaker() {
    let clock = FakeClock::new();
    let lane = due_lane(&clock);
    assert!(lane.take_probe(clock.now()), "another caller takes the probe");
    run(&lane, &clock, &["good"], false).await.unwrap();
    assert!(matches!(lane.availability(clock.now(), TAG), Availability::Open { .. }));
    assert_eq!(lane.concurrency(), 4);
}

#[tokio::test]
async fn a_handed_over_probe_closes_the_breaker() {
    let clock = FakeClock::new();
    let lane = due_lane(&clock);
    assert!(lane.take_probe(clock.now()));
    run(&lane, &clock, &["good"], true).await.unwrap();
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Closed);
    assert_eq!(lane.concurrency(), 8);
}

#[tokio::test]
async fn a_run_that_takes_the_probe_itself_closes_the_breaker() {
    let clock = FakeClock::new();
    let lane = due_lane(&clock);
    run(&lane, &clock, &["good"], false).await.unwrap();
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Closed);
    assert_eq!(lane.concurrency(), 8);
}

#[tokio::test]
async fn an_all_malformed_probe_leaves_the_lane_open_for_a_later_probe() {
    for holds_probe in [false, true] {
        let clock = FakeClock::new();
        let lane = due_lane(&clock);
        if holds_probe {
            assert!(lane.take_probe(clock.now()));
        }
        run(&lane, &clock, &["bad", "bad"], holds_probe).await.unwrap();
        assert_eq!(
            lane.availability(clock.now(), TAG),
            Availability::Open { until: Some(clock.now() + secs(60)) },
            "holds_probe {holds_probe}"
        );
        assert_eq!(lane.concurrency(), 4);
        clock.advance(secs(60));
        assert!(lane.take_probe(clock.now()), "a later call may probe again");
    }
}

#[tokio::test]
async fn a_probe_with_one_good_reply_closes_the_breaker() {
    let clock = FakeClock::new();
    let lane = due_lane(&clock);
    run(&lane, &clock, &["good", "bad"], false).await.unwrap();
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Closed);
}

#[tokio::test]
async fn the_decision_menu_row_is_labelled_gateway() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "model", "").await;
    let opened = menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    let rows = menu_rows(menu_event(&opened, "models.decision").unwrap());
    let row = rows.iter().find(|r| r.0 == "source").unwrap();
    assert_eq!(row.1, ["Gateway", "auto (none in use)"]);
    finish(front, handle).await;
}

#[test]
fn the_settings_title_names_the_gateway() {
    assert_eq!(settings_index::title("judge.jev_gateway"), "Decision judge gateway");
}
