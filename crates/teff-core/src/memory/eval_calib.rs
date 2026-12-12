//! Sieve calibration: the miss rate and pass-through volume per threshold, shape and source (47-18).

use super::cards::MemCard;
use super::eval_tiers::EvalCtx;
use super::sieve::SieveShape;

/// One labelled question and card pair.
#[derive(Clone, Debug, PartialEq)]
pub struct Triple {
    pub question: String,
    pub card: MemCard,
    pub relevant: bool,
}

/// The figures of one source, shape and threshold.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibRow {
    pub source: String,
    pub shape: SieveShape,
    pub threshold: f64,
    pub miss: f64,
    pub pass_through: f64,
    pub mean_passed: f64,
    pub relevant: usize,
    pub negatives: usize,
}

/// Every row of one calibration run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibReport {
    pub rows: Vec<CalibRow>,
}

impl CalibReport {
    /// The shape and the highest threshold of `source` whose miss is at most 0.5%; none when no row qualifies.
    pub fn choice(&self, _source: &str) -> Option<(SieveShape, f64)> {
        unimplemented!("47-18: choice")
    }

    /// True when every source has a choice.
    pub fn gates_passed(&self) -> bool {
        unimplemented!("47-18: gates_passed")
    }

    pub fn render(&self) -> String {
        unimplemented!("47-18: render")
    }
}

/// `n` labelled triples from the C2 questions of the seed in `ctx`, the same for the same seed.
pub fn make_triples(_ctx: &EvalCtx, _n: usize) -> Vec<Triple> {
    unimplemented!("47-18: make_triples")
}

// [SOT:mem:eval-calib] The sieve's scores over 2,000 triples, read at four thresholds in both shapes.
pub fn run(_ctx: &EvalCtx) -> Result<CalibReport, String> {
    unimplemented!("47-18: run")
}
