//! Judge modes without the local tier: `auto | remote | off`, the S1 rule, and consent (23/01).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use teff_gate::ask::{AnswerSink, Asker, Use};
use teff_gate::judge::{Judge, JudgeError, JudgeMode, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

struct Remote(AtomicUsize);

impl Remote {
    fn new() -> Arc<Self> {
        Arc::new(Self(AtomicUsize::new(0)))
    }
    fn calls(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Judge for Remote {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 6000 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        self.0.fetch_add(reqs.len(), Ordering::SeqCst);
        reqs.iter()
            .map(|r| {
                Ok(JudgeReply {
                    answers: r
                        .questions
                        .iter()
                        .map(|_| Answer {
                            probabilities: vec![0.9],
                            decoded: Decoded::Noul(true),
                            checkpoint: "remote-model".into(),
                            cached: false,
                        })
                        .collect(),
                    usage: None,
                    provider: "mock".into(),
                    model: "judge-model".into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
}

#[derive(Default)]
struct Sink {
    warnings: Mutex<Vec<String>>,
}

impl AnswerSink for Sink {
    fn record(&self, _: Use, _: &Card, _: &Question, _: &Answer) {}
    fn warning(&self, cause: &str) {
        self.warnings.lock().unwrap().push(cause.to_string());
    }
}

fn q() -> Question {
    Question { kind: Kind::Noul, text: "in scope?".into(), options: vec![] }
}

fn card() -> Card {
    Card { text: "a card".into() }
}

fn bare() -> (Asker, Arc<Sink>) {
    let sink = Arc::new(Sink::default());
    (Asker::new(Arc::new(|s| s.split_whitespace().count()), Some(sink.clone())), sink)
}

#[test]
fn consent_decides_whether_auto_and_remote_can_ask_anyone() {
    for (mode, consent, want) in [
        (JudgeMode::Auto, false, JudgeMode::Off),
        (JudgeMode::Remote, false, JudgeMode::Off),
        (JudgeMode::Off, false, JudgeMode::Off),
        (JudgeMode::Auto, true, JudgeMode::Auto),
        (JudgeMode::Remote, true, JudgeMode::Remote),
        (JudgeMode::Off, true, JudgeMode::Off),
    ] {
        assert_eq!(mode.with_remote_consent(consent), want, "{mode:?} consent {consent}");
    }
}

#[test]
fn the_old_laya_value_parses_as_auto_and_no_mode_prints_laya() {
    assert_eq!(serde_json::from_str::<JudgeMode>("\"laya\"").unwrap(), JudgeMode::Auto);
    for (text, mode) in [("auto", JudgeMode::Auto), ("remote", JudgeMode::Remote), ("off", JudgeMode::Off)] {
        assert_eq!(serde_json::from_str::<JudgeMode>(&format!("\"{text}\"")).unwrap(), mode);
        assert_eq!(mode.as_str(), text);
        assert_eq!(serde_json::to_string(&mode).unwrap(), format!("\"{text}\""));
    }
    assert!(serde_json::from_str::<JudgeMode>("\"turbo\"").is_err());
}

#[test]
fn a_remote_tier_makes_auto_and_remote_available_and_off_never() {
    let ask = Asker::new(Arc::new(|s| s.len()), None);
    let remote = Remote::new();
    ask.set_remote(remote.clone());
    for (mode, available) in [(JudgeMode::Auto, true), (JudgeMode::Remote, true), (JudgeMode::Off, false)] {
        ask.set_mode(mode);
        assert_eq!(ask.available(), available, "{mode:?}");
        assert_eq!(ask.has_model_tier(), available, "{mode:?}");
    }
    ask.set_mode(JudgeMode::Off);
    let rows = ask.ask(Use::Scope, &card(), &[q()]);
    assert_eq!(rows[0].decoded, Decoded::Unknown);
    assert_eq!(remote.calls(), 0, "Off must not send a card");
    ask.set_mode(JudgeMode::Auto);
    assert_eq!(ask.ask(Use::Scope, &card(), &[q()])[0].decoded, Decoded::Noul(true));
    assert_eq!(remote.calls(), 1);
}

#[test]
fn with_no_remote_tier_auto_and_remote_are_not_available_either() {
    let (ask, sink) = bare();
    for mode in [JudgeMode::Auto, JudgeMode::Remote, JudgeMode::Off] {
        ask.set_mode(mode);
        assert!(!ask.available(), "{mode:?}");
        assert!(!ask.has_model_tier(), "{mode:?}");
        assert!(!ask.has_remote());
        assert_eq!(ask.ask(Use::Coverage, &card(), &[q()])[0].decoded, Decoded::Unknown);
    }
    // The old "laya absent" warning is gone: nothing is warned about a missing local model.
    assert!(sink.warnings.lock().unwrap().is_empty(), "{:?}", sink.warnings.lock().unwrap());
}

#[test]
fn a_scripted_asker_is_available_in_auto_and_remote_but_not_off() {
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|_| Answer { probabilities: vec![0.8], decoded: Decoded::Noul(false), checkpoint: "script".into(), cached: false })
            .collect()
    }));
    assert!(ask.available() && ask.has_model_tier());
    ask.set_mode(JudgeMode::Off);
    assert!(!ask.available() && !ask.has_model_tier());
    assert_eq!(ask.ask(Use::Scope, &card(), &[q()])[0].decoded, Decoded::Unknown);
    ask.set_mode(JudgeMode::Auto);
    assert_eq!(ask.ask(Use::Scope, &card(), &[q()])[0].decoded, Decoded::Noul(false));
}

#[test]
fn status_lists_only_the_remote_tier_and_nothing_when_off() {
    let ask = Asker::new(Arc::new(|s| s.len()), None);
    ask.set_remote(Remote::new());
    ask.set_mode(JudgeMode::Auto);
    assert_eq!(ask.judge_status().tiers, vec![Tier::Remote]);
    ask.set_mode(JudgeMode::Remote);
    assert_eq!(ask.judge_status().tiers, vec![Tier::Remote]);
    ask.set_mode(JudgeMode::Off);
    let status = ask.judge_status();
    assert!(status.tiers.is_empty() && !status.leaves_machine, "{status:?}");
}
