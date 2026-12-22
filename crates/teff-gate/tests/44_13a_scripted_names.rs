//! 44-13a: the scripted names replace the old ones and the crate holds no `laya` identifier.

use std::sync::Arc;

use teff_gate::ask::{Asker, ScriptedUseCount, TierCount, Use, reset_scripted_counts, scripted_counts, scripted_use_counts, unknown};
use teff_gate::judge::{JudgeMode, Tier};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

#[test]
fn new_names_exist_and_count() {
    reset_scripted_counts();
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter().enumerate().map(|(i, _)| if i == 0 {
            Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }
        } else { unknown(0) }).collect()
    }));
    let card = Card { text: "small task".into() };
    let q = Question { kind: Kind::Noul, text: "needs a plan?".into(), options: vec![] };
    let answers = ask.ask(Use::NeedsPlan, &card, &[q.clone(), q]);
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert_eq!(scripted_counts(), (2, 1));
    assert_eq!(scripted_use_counts(), vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2, unknown: 1, skipped: 0 })]);
    reset_scripted_counts();
    assert_eq!(scripted_counts(), (0, 0));
    assert!(scripted_use_counts().is_empty());
    let mut total = tier([1, 2, 3, 4, 5]);
    total += tier([10, 20, 30, 40, 50]);
    assert_eq!(total, tier([11, 22, 33, 44, 55]));
}

// Built field by field so the literal compiles both beside and after the old fields.
fn tier(values: [u64; 5]) -> TierCount {
    let mut count = TierCount::default();
    set_tier(&mut count, values);
    count
}

fn set_tier(count: &mut TierCount, [remote, scripted, fallback, remote_unknown, scripted_unknown]: [u64; 5]) {
    count.remote = remote;
    count.scripted = scripted;
    count.fallback = fallback;
    count.remote_unknown = remote_unknown;
    count.scripted_unknown = scripted_unknown;
}

#[test]
fn stored_value_is_unchanged() {
    assert_eq!(Tier::Scripted.as_str(), "scripted");
    assert_eq!(serde_json::to_string(&Tier::Scripted).unwrap(), "\"scripted\"");
    assert_eq!(serde_json::from_str::<Tier>("\"scripted\"").unwrap(), Tier::Scripted);
}

#[test]
fn judge_mode_refuses_laya() {
    assert!(serde_json::from_str::<JudgeMode>("\"laya\"").is_err());
    for (text, mode) in [("auto", JudgeMode::Auto), ("remote", JudgeMode::Remote), ("off", JudgeMode::Off)] {
        assert_eq!(serde_json::from_str::<JudgeMode>(&format!("\"{text}\"")).unwrap(), mode);
    }
}

