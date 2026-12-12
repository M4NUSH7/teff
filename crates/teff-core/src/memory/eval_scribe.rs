//! Scribe write quality: capture, support and tag accuracy over generated sessions (47-19).

use super::eval_tiers::EvalCtx;
use super::scribe::ScribeSpan;

/// One decision planted in a case: the words its stored row must carry, the words of its reason and its tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub keywords: Vec<String>,
    pub why_keywords: Vec<String>,
    pub tags: Vec<String>,
}

/// One generated session, the reply the scribe is replayed with and the decisions planted in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeCase {
    pub span: ScribeSpan,
    pub reply: String,
    pub labels: Vec<Label>,
}

/// The counts behind capture, support and tag accuracy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScribeEvalReport {
    pub cases: usize,
    pub labels: usize,
    pub captured: usize,
    pub rows: usize,
    pub supported: usize,
    pub tag_ok: usize,
}

impl ScribeEvalReport {
    /// Captured labels over labels.
    pub fn capture(&self) -> f64 {
        unimplemented!("47-19: capture")
    }

    /// Supported rows over rows.
    pub fn support(&self) -> f64 {
        unimplemented!("47-19: support")
    }

    /// Rows with the label's tags over rows.
    pub fn tags(&self) -> f64 {
        unimplemented!("47-19: tags")
    }

    /// True when capture is at least 95% and support at least 98%.
    pub fn gates_passed(&self) -> bool {
        unimplemented!("47-19: gates_passed")
    }

    pub fn render(&self) -> String {
        unimplemented!("47-19: render")
    }
}

/// `n` sessions with 1 to 4 planted decisions each, the same for the same seed.
pub fn generate_cases(_seed: u64, _n: usize) -> Vec<ScribeCase> {
    unimplemented!("47-19: generate_cases")
}

// [SOT:mem:eval-scribe] Each case is replayed through the scribe into a scratch store under `ctx.root`, removed after.
pub fn run(_ctx: &EvalCtx) -> Result<ScribeEvalReport, String> {
    unimplemented!("47-19: run")
}

/// The measures of the given cases; `run` is this over 50 generated cases of the seed in `ctx`.
pub fn score(_ctx: &EvalCtx, _cases: &[ScribeCase]) -> Result<ScribeEvalReport, String> {
    unimplemented!("47-19: score")
}
