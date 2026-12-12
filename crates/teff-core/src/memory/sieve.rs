//! The sieve: one yes-or-no question per card, every candidate read, card text treated as untrusted data (47-09).

use teff_gate::ask::Asker;

use super::cards::MemCard;
use crate::config::Settings;

/// Where the card text goes in the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SieveShape {
    /// In its own `card` field, with the question carrying a data sentence.
    Instructions,
    /// In the `text` field with the sentence, the question being only the question.
    Input,
}

/// How the sieve asks and where it cuts.
#[derive(Clone, Debug, PartialEq)]
pub struct SieveCfg {
    pub pass_at: f64,
    pub shape: SieveShape,
    /// Cards per `ask_batch` call.
    pub batch: usize,
}

impl SieveCfg {
    /// The pass point and shape given, with batches of 1,000 cards.
    pub fn new(pass_at: f64, shape: SieveShape) -> Self {
        SieveCfg { pass_at, shape, batch: 1000 }
    }

    /// `memory.sieve.pass_at` and `memory.sieve.shape` from the settings.
    pub fn from_settings(_settings: &Settings) -> Self {
        unimplemented!("47-09: from_settings")
    }
}

/// Whether a model answered or the keyword rule did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SieveMode {
    Model,
    Fallback,
}

/// What one sieve run kept: the passed ids in card order, the probability of yes of each examined card and the cost in calls.
#[derive(Clone, Debug, PartialEq)]
pub struct SieveResult {
    pub passed: Vec<String>,
    pub scores: Vec<(String, f64)>,
    pub examined: usize,
    pub mode: SieveMode,
    pub calls: usize,
}

// [SOT:mem:sieve] One Noul question per card, batches of 1,000, card text wrapped and never in the instruction.
pub fn sieve(_asker: Option<&Asker>, _question: &str, _tags: &[String], _cards: &[MemCard], _cfg: &SieveCfg) -> SieveResult {
    unimplemented!("47-09: sieve")
}

/// Whether the lower-cased question asks to be sure: `be sure`, `make sure`, `exhaustive`, `every record` or `check everything`.
pub fn asks_to_be_sure(_question: &str) -> bool {
    unimplemented!("47-09: asks_to_be_sure")
}

/// Whether the caller sieves the whole store: asked for, no candidates, or a store of at most `max_cards`.
pub fn exhaustive_wanted(_requested: bool, _candidates: usize, _total_cards: usize, _max_cards: usize) -> bool {
    unimplemented!("47-09: exhaustive_wanted")
}
