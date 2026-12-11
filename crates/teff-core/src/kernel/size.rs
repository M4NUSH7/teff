//! The size of a request and its one-way promotion.

use super::types::{Size, Stage};

/// What the run has shown so far; the caller counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Signal {
    /// Distinct paths changed in the working tree since the run started.
    pub files_written: usize,
    /// The touched paths have declared check commands.
    pub declared_checks: bool,
    /// The work turned out to need a plan.
    pub plan_needed: bool,
}

const SMALL: &[Stage] = &[Stage::Work, Stage::Check];
const MEDIUM: &[Stage] = &[Stage::Work, Stage::Check, Stage::Checkpoint];
const LARGE: &[Stage] = &[
    Stage::Plan,
    Stage::Work,
    Stage::Check,
    Stage::Verify,
    Stage::Checkpoint,
];

// [SOT:kernel:size] `Large` for plan mode or `p_plan >= plan_at`, else `Small`.
pub fn initial_size(p_plan: Option<f32>, plan_mode: bool, plan_at: f32) -> Size {
    if plan_mode || p_plan.is_some_and(|p| p >= plan_at) {
        Size::Large
    } else {
        Size::Small
    }
}

// [SOT:kernel:size] Never below `current`: two files or declared checks give `Medium`, a needed plan `Large`.
pub fn promote(current: Size, signal: &Signal) -> Size {
    let computed = if signal.plan_needed {
        Size::Large
    } else if signal.files_written >= 2 || signal.declared_checks {
        Size::Medium
    } else {
        Size::Small
    };
    current.max(computed)
}

/// The stages a size runs; `Large` repeats the last four per milestone.
pub fn stages_of(size: Size) -> &'static [Stage] {
    match size {
        Size::Small => SMALL,
        Size::Medium => MEDIUM,
        Size::Large => LARGE,
    }
}
