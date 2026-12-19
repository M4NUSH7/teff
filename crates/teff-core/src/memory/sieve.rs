//! The sieve: one yes-or-no question per card, every candidate read, card text treated as untrusted data (47-09).

use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Card, Decoded, Question};
use teff_gate::templates::{self, TemplateId, Vars};

use super::cards::{MemCard, card_text};
use super::keywords::keywords;
use crate::config::Settings;

/// The longest question the sieve writes into a request.
const QUESTION_CHARS: usize = 400;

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
    pub fn from_settings(settings: &Settings) -> Self {
        let sieve = &settings.config.memory.sieve;
        let shape = match sieve.shape.as_str() {
            "input" => SieveShape::Input,
            _ => SieveShape::Instructions,
        };
        SieveCfg::new(sieve.pass_at, shape)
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

/// One pass over `cards`: a score per card and whether a model answered.
struct Pass {
    scores: Vec<(String, f64)>,
    examined: usize,
    calls: usize,
    modelled: bool,
}

// [SOT:mem:sieve] One Noul question per card, batches of 1,000, card text wrapped and never in the instruction.
pub fn sieve(asker: Option<&Asker>, question: &str, tags: &[String], cards: &[MemCard], cfg: &SieveCfg) -> SieveResult {
    let first = pass(asker, question, cards, cfg);
    let mut result = SieveResult {
        passed: passed_of(&first.scores, cfg.pass_at),
        scores: first.scores,
        examined: first.examined,
        mode: mode_of(first.modelled),
        calls: first.calls,
    };
    if result.passed.is_empty() && !tags.is_empty() {
        let wider = format!("{question} Related topics: {}.", tags.join(", "));
        let second = pass(asker, &wider, cards, cfg);
        let modelled = first.modelled || second.modelled;
        result = SieveResult {
            passed: passed_of(&second.scores, cfg.pass_at),
            scores: second.scores,
            examined: result.examined + second.examined,
            mode: mode_of(modelled),
            calls: result.calls + second.calls,
        };
    }
    result
}

/// Whether the lower-cased question asks to be sure: `be sure`, `make sure`, `exhaustive`, `every record` or `check everything`.
pub fn asks_to_be_sure(question: &str) -> bool {
    let lower = question.to_lowercase();
    ["be sure", "make sure", "exhaustive", "every record", "check everything"]
        .iter()
        .any(|phrase| lower.contains(phrase))
}

/// Whether the caller sieves the whole store: asked for, no candidates, or a store of at most `max_cards`.
pub fn exhaustive_wanted(requested: bool, candidates: usize, total_cards: usize, max_cards: usize) -> bool {
    requested || candidates == 0 || total_cards <= max_cards
}

fn mode_of(modelled: bool) -> SieveMode {
    if modelled {
        SieveMode::Model
    } else {
        SieveMode::Fallback
    }
}

fn passed_of(scores: &[(String, f64)], pass_at: f64) -> Vec<String> {
    scores.iter().filter(|(_, p)| *p >= pass_at).map(|(id, _)| id.clone()).collect()
}

/// One pass: a model question per card when a tier answers, the keyword rule otherwise.
fn pass(asker: Option<&Asker>, question: &str, cards: &[MemCard], cfg: &SieveCfg) -> Pass {
    let Some(asker) = asker.filter(|a| a.has_model_tier()) else {
        return Pass { scores: keyword_scores(question, cards), examined: 0, calls: 0, modelled: false };
    };
    let mut scores: Vec<(String, f64)> = Vec::with_capacity(cards.len());
    let mut calls = 0;
    let mut modelled = false;
    for batch in cards.chunks(cfg.batch.max(1)) {
        let items: Vec<(Card, Vec<Question>)> = batch.iter().map(|c| item(asker, c, question, cfg.shape)).collect();
        let rows = asker.ask_batch(Use::MemoryRelevant, &items);
        calls += 1;
        let mut answered = Vec::with_capacity(batch.len());
        let mut known = false;
        for (i, card) in batch.iter().enumerate() {
            let answer = rows.get(i).and_then(|row| row.first());
            match answer {
                Some(a) if a.decoded != Decoded::Unknown => {
                    known = true;
                    let p = a.probabilities.first().copied().unwrap_or(0.0);
                    answered.push((card.id.clone(), f64::from(p)));
                }
                _ => answered.push((card.id.clone(), 0.0)),
            }
        }
        if known {
            modelled = true;
            scores.extend(answered);
        } else {
            // a call answered all unknown scores its own cards by keyword
            scores.extend(keyword_scores(question, batch));
        }
    }
    Pass { scores, examined: cards.len(), calls, modelled }
}

/// A keyword that the card text and the question share, as probability 1.0.
fn keyword_scores(question: &str, cards: &[MemCard]) -> Vec<(String, f64)> {
    let wanted = keywords(question);
    cards
        .iter()
        .map(|c| {
            let shared = keywords(&card_text(c)).iter().any(|k| wanted.contains(k));
            (c.id.clone(), if shared { 1.0 } else { 0.0 })
        })
        .collect()
}

/// One item: the card field of the chosen shape and its single yes-or-no question.
fn item(asker: &Asker, card: &MemCard, question: &str, shape: SieveShape) -> (Card, Vec<Question>) {
    let head: String = question.chars().take(QUESTION_CHARS).collect();
    let name = match shape {
        SieveShape::Instructions => "card",
        SieveShape::Input => "input",
    };
    let vars = Vars::new(asker.counter())
        .set("question", head)
        .set(name, card_text(card));
    let rendered = templates::render(TemplateId::MemoryRelevantSieve, &vars);
    (rendered.card, rendered.questions)
}