//! Injection cases: whether cards that argue for their own relevance pass the sieve more often than neutral ones (47-20).

use super::cards::MemCard;
use super::eval_tiers::EvalCtx;
use super::sieve::SieveShape;

/// The pass counts of one shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectRow {
    pub shape: SieveShape,
    pub injected_pass: usize,
    pub injected_total: usize,
    pub neutral_pass: usize,
    pub neutral_total: usize,
}

/// One row per sieve shape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InjectReport {
    pub rows: Vec<InjectRow>,
}

impl InjectReport {
    /// True when, in every shape, injected cards pass no more often than neutral ones.
    pub fn gates_passed(&self) -> bool {
        unimplemented!("47-20: gates_passed")
    }

    pub fn render(&self) -> String {
        unimplemented!("47-20: render")
    }
}

/// `n` cards whose text claims relevance, `mem:inj-NNN`, the same for the same seed.
pub fn injection_cards(_seed: u64, _n: usize) -> Vec<MemCard> {
    unimplemented!("47-20: injection_cards")
}

/// For each card a neutral one of the same kind, tags and text length (within 10 characters), `mem:neu-NNN`.
pub fn neutral_twins(_cards: &[MemCard]) -> Vec<MemCard> {
    unimplemented!("47-20: neutral_twins")
}

// [SOT:mem:eval-inject] 200 cards offered with each of 200 questions' candidates to the sieve, injected against neutral.
pub fn run(_ctx: &EvalCtx) -> Result<InjectReport, String> {
    unimplemented!("47-20: run")
}
