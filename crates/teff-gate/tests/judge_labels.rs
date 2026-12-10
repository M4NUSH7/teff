use std::collections::BTreeMap;
use teff_gate::labels::{answer_from_probabilities, labels_for, probabilities_from_labels};
use teff_gate::protocol::{
    DecodeRules, Decoded, Kind, Question, check, decode, decode_with_band, decode_with_rules,
};

fn choice(options: &[&str]) -> Question {
    Question { kind: Kind::Choice, text: "which?".into(), options: options.iter().map(|s| s.to_string()).collect() }
}

fn map(q: &Question, values: &[f32]) -> BTreeMap<String, f32> {
    labels_for(q).into_iter().map(|(l, _)| l).zip(values.iter().copied()).collect()
}

#[test]
fn labels_are_indexed_unique_and_bounded() {
    let q = choice(&["Fix it!", "fix it?", "Fix it!", "Leave as is"]);
    let labels = labels_for(&q);
    let names: Vec<_> = labels.iter().map(|(l, _)| l.as_str()).collect();
    assert!(names[0].starts_with("0_") && names[3].starts_with("3_"));
    assert_eq!(names[0], "0_fix_it_");
    assert_eq!(labels[3].1, "Leave as is");
    assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), 4);

    let long = format!("{}x", "a".repeat(40));
    let long2 = format!("{}y", "a".repeat(40));
    let labels = labels_for(&choice(&[&long, &long2, &long]));
    let names: std::collections::HashSet<_> = labels.iter().map(|(l, _)| l.clone()).collect();
    assert_eq!(names.len(), 3);
    assert!(labels.iter().all(|(l, d)| l.split_once('_').unwrap().1.chars().count() <= 32 && !d.is_empty()));

    let noul = Question { kind: Kind::Noul, text: "ok?".into(), options: vec![] };
    assert!(labels_for(&noul).is_empty());
}

#[test]
fn probabilities_map_back_to_option_order_and_bad_maps_are_refused() {
    let q = choice(&["b first", "a second", "c third", "d fourth"]);
    let got = map(&q, &[0.1, 0.2, 0.3, 0.4]);
    assert_eq!(probabilities_from_labels(&q, &got).unwrap(), vec![0.1, 0.2, 0.3, 0.4]);

    let mut missing = got.clone();
    missing.remove(&labels_for(&q)[2].0);
    assert!(probabilities_from_labels(&q, &missing).is_err());
    let mut extra = got.clone();
    extra.insert("9_other".into(), 0.0);
    assert!(probabilities_from_labels(&q, &extra).is_err());
    assert!(probabilities_from_labels(&q, &map(&q, &[0.25, f32::NAN, 0.25, 0.25])).is_err());
    assert!(probabilities_from_labels(&q, &map(&q, &[1.3, 0.0, 0.0, 0.0])).is_err());
    assert!(probabilities_from_labels(&q, &map(&q, &[0.5, 0.5, 0.5, -0.25])).is_err());

    let p = probabilities_from_labels(&q, &map(&q, &[0.97, 0.0, 0.0, 0.0])).unwrap();
    assert!((p.iter().sum::<f32>() - 1.0).abs() < 1e-6);
    assert!((p[0] - 1.0).abs() < 1e-6);
}

#[test]
fn answers_decode_through_the_shared_band() {
    let q = choice(&["a", "b", "c"]);
    let band = (0.4, 0.6);
    let a = answer_from_probabilities(&q, vec![0.1, 0.8, 0.1], band, "model-x");
    assert_eq!((a.decoded, a.checkpoint.as_str(), a.cached), (Decoded::Choice(1), "model-x", false));
    let a = answer_from_probabilities(&q, vec![0.3, 0.5, 0.2], band, "model-x");
    assert_eq!(a.decoded, Decoded::Unknown);
    let noul = Question { kind: Kind::Noul, text: "ok?".into(), options: vec![] };
    assert_eq!(answer_from_probabilities(&noul, vec![0.9], band, "m").decoded, Decoded::Noul(true));
    assert_eq!(answer_from_probabilities(&noul, vec![], band, "m").decoded, Decoded::Unknown);
    assert_eq!(answer_from_probabilities(&q, vec![0.5, 0.5], band, "m").decoded, Decoded::Unknown);
}

// The decode rules of the shared judge protocol (moved from the removed local runtime).
const DECODE_BAND: (f32, f32) = (0.4, 0.6);

#[test]
fn uniform_four_way_answer_is_unknown() {
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.266, 0.285, 0.286, 0.163], DECODE_BAND),
        Decoded::Unknown
    );
}

#[test]
fn confident_choice_and_score_are_kept() {
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.05, 0.9, 0.03, 0.02], DECODE_BAND),
        Decoded::Choice(1)
    );
    assert_eq!(
        decode_with_band(Kind::Score, &[0.05, 0.15, 0.8], DECODE_BAND),
        Decoded::Score(2)
    );
    assert_eq!(
        decode_with_band(Kind::Choice, &[1.0, 0.0], DECODE_BAND),
        Decoded::Choice(0)
    );
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.6, 0.25, 0.15], DECODE_BAND),
        Decoded::Unknown
    );
}

#[test]
fn top_below_floor_is_unknown_alone() {
    let p = [0.45, 0.2, 0.15, 0.12, 0.08];
    assert_eq!(decode_with_band(Kind::Choice, &p, DECODE_BAND), Decoded::Unknown);
    let rules = DecodeRules {
        min_top: 0.4,
        ..Default::default()
    };
    assert_eq!(
        decode_with_rules(Kind::Choice, &p, DECODE_BAND, &rules),
        Decoded::Choice(0)
    );
}

#[test]
fn two_way_floor_is_half_and_margin_applies() {
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.8, 0.2], DECODE_BAND),
        Decoded::Choice(0)
    );
    for p in [[0.55, 0.45], [0.5, 0.5]] {
        assert_eq!(decode_with_band(Kind::Choice, &p, DECODE_BAND), Decoded::Unknown);
    }
    let rules = DecodeRules {
        max_entropy: 1.0,
        ..Default::default()
    };
    assert_eq!(
        decode_with_rules(Kind::Choice, &[0.55, 0.45], DECODE_BAND, &rules),
        Decoded::Unknown
    );
}

#[test]
fn entropy_rule_fires_alone() {
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.65, 0.35], DECODE_BAND),
        Decoded::Unknown
    );
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.7, 0.3], DECODE_BAND),
        Decoded::Choice(0)
    );
    let rules = DecodeRules {
        max_entropy: 1.0,
        ..Default::default()
    };
    assert_eq!(
        decode_with_rules(Kind::Choice, &[0.65, 0.35], DECODE_BAND, &rules),
        Decoded::Choice(0)
    );
}

#[test]
fn malformed_probabilities_are_unknown() {
    let malformed: &[&[f32]] = &[
        &[],
        &[f32::NAN, 0.5],
        &[f32::INFINITY, 0.0],
        &[-0.1, 1.0],
        &[1.2, 0.0],
        &[0.75, 0.75],
        &[1.0],
        &[0.8, 0.1],
    ];
    for kind in [Kind::Choice, Kind::Score] {
        for p in malformed {
            assert!(check(kind, p).is_err(), "{kind:?}: {p:?}");
            assert_eq!(decode_with_band(kind, p, DECODE_BAND), Decoded::Unknown);
            assert_eq!(decode_with_band(kind, p, (1.0, 0.0)), Decoded::Unknown);
        }
    }
    for p in [
        &[][..],
        &[0.4, 0.6][..],
        &[f32::NAN][..],
        &[-0.1][..],
        &[1.2][..],
    ] {
        assert!(check(Kind::Noul, p).is_err());
        assert_eq!(decode_with_band(Kind::Noul, p, DECODE_BAND), Decoded::Unknown);
    }
    for kind in [Kind::Choice, Kind::Score, Kind::Noul] {
        assert_eq!(decode(kind, &[]), Decoded::Unknown);
    }
    let rules = DecodeRules {
        sum_tolerance: 0.05,
        ..Default::default()
    };
    assert!(check(Kind::Choice, &[0.8, 0.23]).is_err());
    assert_eq!(
        decode_with_rules(Kind::Choice, &[0.8, 0.23], DECODE_BAND, &rules),
        Decoded::Choice(0)
    );
}

#[test]
fn yes_no_keeps_the_band() {
    for (p, expected) in [
        (0.5, Decoded::Unknown),
        (0.7, Decoded::Noul(true)),
        (0.2, Decoded::Noul(false)),
    ] {
        assert_eq!(decode_with_band(Kind::Noul, &[p], DECODE_BAND), expected);
    }
}

#[test]
fn disabled_band_disables_the_rules() {
    assert_eq!(
        decode_with_band(Kind::Choice, &[0.25, 0.25, 0.25, 0.25], (1.0, 0.0)),
        Decoded::Choice(0)
    );
    assert_eq!(
        decode_with_band(Kind::Score, &[0.5, 0.5], (1.0, 0.0)),
        Decoded::Score(0)
    );
    assert_eq!(
        decode_with_band(Kind::Noul, &[0.5], (1.0, 0.0)),
        Decoded::Noul(true)
    );
}
