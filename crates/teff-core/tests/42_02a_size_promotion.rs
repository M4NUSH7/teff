//! The size of a request and its one-way promotion.

use teff_core::kernel::size::{Signal, initial_size, promote, stages_of};
use teff_core::kernel::types::{Size, Stage};

const SIZES: [Size; 3] = [Size::Small, Size::Medium, Size::Large];

#[test]
fn plan_mode_gives_large() {
    assert_eq!(initial_size(None, true, 0.65), Size::Large);
}

#[test]
fn p_at_threshold_gives_large() {
    assert_eq!(initial_size(Some(0.65), false, 0.65), Size::Large);
    assert_eq!(initial_size(Some(0.64), false, 0.65), Size::Small);
}

#[test]
fn no_signal_gives_small() {
    assert_eq!(initial_size(None, false, 0.65), Size::Small);
}

#[test]
fn second_file_promotes_to_medium() {
    assert_eq!(promote(Size::Small, &Signal { files_written: 2, ..Signal::default() }), Size::Medium);
    assert_eq!(promote(Size::Small, &Signal { files_written: 1, ..Signal::default() }), Size::Small);
}

#[test]
fn declared_checks_promote_to_medium() {
    assert_eq!(promote(Size::Small, &Signal { declared_checks: true, ..Signal::default() }), Size::Medium);
}

#[test]
fn plan_needed_promotes_to_large() {
    let signal = Signal { plan_needed: true, ..Signal::default() };
    assert_eq!(promote(Size::Small, &signal), Size::Large);
    assert_eq!(promote(Size::Medium, &signal), Size::Large);
}

#[test]
fn promotion_never_demotes() {
    let mut cases = 0;
    for size in SIZES {
        for files_written in [0, 2] {
            for declared_checks in [false, true] {
                for plan_needed in [false, true] {
                    let signal = Signal { files_written, declared_checks, plan_needed };
                    assert!(promote(size, &signal) >= size, "{size:?} with {signal:?}");
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 24);
}

#[test]
fn stages_match_the_table() {
    assert_eq!(stages_of(Size::Small), [Stage::Work, Stage::Check]);
    assert_eq!(stages_of(Size::Medium), [Stage::Work, Stage::Check, Stage::Checkpoint]);
    assert_eq!(stages_of(Size::Large), [Stage::Plan, Stage::Work, Stage::Check, Stage::Verify, Stage::Checkpoint]);
}
