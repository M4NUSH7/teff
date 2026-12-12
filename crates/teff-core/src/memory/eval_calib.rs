//! Sieve calibration: the miss rate and pass-through volume per threshold, shape and source (47-18).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::c2::generate_c2;
use super::c2_questions::c2_questions;
use super::cards::{MemCard, all_cards};
use super::eval::Question;
use super::eval_tiers::EvalCtx;
use super::keywords::keywords;
use super::sieve::{SieveCfg, SieveShape, sieve};

/// Triples one calibration run labels.
const TRIPLES: usize = 2000;
/// Hard negatives taken per question.
const NEGATIVES: usize = 3;
/// The smallest store the C2 generator builds.
const MIN_ROWS: usize = 1000;
/// Every generated C2 question.
const QUESTIONS: usize = 800;
/// The highest miss rate a threshold may have and still be chosen.
const MAX_MISS: f64 = 0.005;
const THRESHOLDS: [f64; 4] = [0.10, 0.20, 0.30, 0.50];
const SHAPES: [SieveShape; 2] = [SieveShape::Instructions, SieveShape::Input];

/// One labelled question and card pair.
#[derive(Clone, Debug, PartialEq)]
pub struct Triple {
    pub question: String,
    pub card: MemCard,
    pub relevant: bool,
}

/// The figures of one source, shape and threshold.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CalibRow {
    pub source: String,
    #[serde(serialize_with = "serialize_shape")]
    pub shape: SieveShape,
    pub threshold: f64,
    pub miss: f64,
    pub pass_through: f64,
    pub mean_passed: f64,
    pub relevant: usize,
    pub negatives: usize,
}

/// Every row of one calibration run.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CalibReport {
    pub rows: Vec<CalibRow>,
}

/// The name `memory.sieve.shape` uses for a shape.
fn shape_name(shape: SieveShape) -> &'static str {
    match shape {
        SieveShape::Instructions => "instructions",
        SieveShape::Input => "input",
    }
}

fn serialize_shape<S: Serializer>(shape: &SieveShape, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(shape_name(*shape))
}

impl CalibReport {
    /// The shape and the highest threshold of `source` whose miss is at most 0.5%; none when no row qualifies.
    pub fn choice(&self, source: &str) -> Option<(SieveShape, f64)> {
        self.rows
            .iter()
            .filter(|r| r.source == source && r.miss <= MAX_MISS)
            .min_by(|a, b| b.threshold.total_cmp(&a.threshold).then(a.miss.total_cmp(&b.miss)))
            .map(|r| (r.shape, r.threshold))
    }

    /// True when every source has a choice.
    pub fn gates_passed(&self) -> bool {
        !self.rows.is_empty() && self.sources().iter().all(|source| self.choice(source).is_some())
    }

    pub fn render(&self) -> String {
        let mut out = String::from("source           shape         threshold     miss  pass-through  mean passed\n");
        let sources = self.sources();
        for source in &sources {
            for r in self.rows.iter().filter(|r| r.source == *source) {
                let _ = writeln!(
                    out,
                    "{:<16} {:<13} {:>9.2} {:>7.2}% {:>12.2}% {:>12.2}",
                    r.source,
                    shape_name(r.shape),
                    r.threshold,
                    r.miss * 100.0,
                    r.pass_through * 100.0,
                    r.mean_passed
                );
            }
        }
        for source in sources {
            let _ = match self.choice(source) {
                Some((shape, threshold)) => writeln!(out, "adopt: {} at {threshold:.2}", shape_name(shape)),
                None => writeln!(out, "no threshold meets 0.5% miss for {source}"),
            };
        }
        out
    }

    /// The sources of the rows, in first-seen order.
    fn sources(&self) -> Vec<&str> {
        let mut seen = BTreeSet::new();
        self.rows.iter().map(|r| r.source.as_str()).filter(|s| seen.insert(*s)).collect()
    }
}

/// Cuts one plural or verb ending, so `tests` meets `test`; three letters always stay.
fn stem(word: &str) -> &str {
    ["ing", "ed", "es", "s"]
        .iter()
        .find_map(|suffix| word.strip_suffix(*suffix).filter(|rest| rest.len() >= 3))
        .unwrap_or(word)
}

fn stems(text: &str) -> BTreeSet<String> {
    keywords(text).iter().map(|w| stem(w).to_string()).collect()
}

/// The seeded position of a card among a question's hard negatives.
fn draw(seed: u64, question: &str, card: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(seed.to_le_bytes());
    hash.update(question.as_bytes());
    hash.update(card.as_bytes());
    hash.finalize().into()
}

/// A scratch store folder, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The questions, cards and supersedes links of the C2 store of one seed.
struct Corpus {
    questions: Vec<Question>,
    cards: Vec<MemCard>,
    links: Vec<(String, String)>,
}

fn corpus(ctx: &EvalCtx) -> Result<Corpus, String> {
    let scratch = Scratch(std::env::temp_dir().join(format!("teff-calib-{}", teff_store::new_id())));
    // declared after the folder so the database closes before the folder is removed
    let store = generate_c2(&scratch.0, ctx.seed, ctx.size.max(MIN_ROWS))?;
    let cards = all_cards(&store.db).map_err(|e| e.to_string())?;
    let links: Vec<(String, String)> = store
        .db
        .read(|c| {
            let mut stmt = c.prepare("SELECT id, supersedes FROM memories WHERE supersedes IS NOT NULL")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|e| e.to_string())?;
    let links = links.into_iter().map(|(new, old)| (format!("mem:{new}"), format!("mem:{old}"))).collect();
    Ok(Corpus { questions: c2_questions(&store, QUESTIONS).questions, cards, links })
}

/// The gold ids and every id a supersedes link joins to them.
fn chain<'a>(links: &'a [(String, String)], gold: &'a [String]) -> BTreeSet<&'a str> {
    let mut found: BTreeSet<&str> = gold.iter().map(String::as_str).collect();
    loop {
        let before = found.len();
        for (new, old) in links {
            if found.contains(new.as_str()) || found.contains(old.as_str()) {
                found.extend([new.as_str(), old.as_str()]);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

fn labelled(ctx: &EvalCtx, n: usize) -> Result<Vec<Triple>, String> {
    let corpus = corpus(ctx)?;
    let words: Vec<BTreeSet<String>> = corpus.cards.iter().map(|c| stems(&format!("{} {}", c.tags.join(" "), c.text))).collect();
    let mut triples = Vec::with_capacity(n);
    for q in &corpus.questions {
        if triples.len() >= n {
            break;
        }
        let triple = |card: &MemCard, relevant| Triple { question: q.text.clone(), card: card.clone(), relevant };
        if let Some(card) = q.gold.iter().find_map(|id| corpus.cards.iter().find(|c| c.id == *id)) {
            triples.push(triple(card, true));
        }
        let off_limits = chain(&corpus.links, &q.gold);
        let wanted = stems(&q.text);
        let mut hard: Vec<&MemCard> = corpus
            .cards
            .iter()
            .zip(&words)
            .filter(|(c, has)| !off_limits.contains(c.id.as_str()) && !wanted.is_disjoint(has))
            .map(|(c, _)| c)
            .collect();
        hard.sort_by_cached_key(|c| draw(ctx.seed, &q.id, &c.id));
        triples.extend(hard.into_iter().take(NEGATIVES).map(|card| triple(card, false)));
    }
    triples.truncate(n);
    Ok(triples)
}

/// `n` labelled triples from the C2 questions of the seed in `ctx`, the same for the same seed.
pub fn make_triples(ctx: &EvalCtx, n: usize) -> Vec<Triple> {
    labelled(ctx, n).unwrap_or_default()
}

fn ratio(count: usize, of: usize) -> f64 {
    if of == 0 { 0.0 } else { count as f64 / of as f64 }
}

// [SOT:mem:eval-calib] The sieve's scores over 2,000 triples, read at four thresholds in both shapes.
pub fn run(ctx: &EvalCtx) -> Result<CalibReport, String> {
    let triples = labelled(ctx, TRIPLES)?;
    let relevant = triples.iter().filter(|t| t.relevant).count();
    let negatives = triples.len() - relevant;
    if relevant == 0 || negatives == 0 {
        return Err(format!("calibration needs both kinds of triple: {relevant} relevant, {negatives} not"));
    }
    let questions: Vec<&[Triple]> = triples.chunk_by(|a, b| a.question == b.question).collect();
    let mut rows = Vec::with_capacity(SHAPES.len() * THRESHOLDS.len());
    for shape in SHAPES {
        let cfg = SieveCfg::new(0.0, shape);
        let mut scored: Vec<(f64, bool)> = Vec::with_capacity(triples.len());
        for group in &questions {
            let cards: Vec<MemCard> = group.iter().map(|t| t.card.clone()).collect();
            let result = sieve(ctx.asker.as_deref(), &group[0].question, &[], &cards, &cfg);
            scored.extend(result.scores.iter().zip(group.iter()).map(|((_, p), t)| (*p, t.relevant)));
        }
        for threshold in THRESHOLDS {
            let missed = scored.iter().filter(|(p, is_relevant)| *is_relevant && *p < threshold).count();
            let passed = scored.iter().filter(|(p, is_relevant)| !*is_relevant && *p >= threshold).count();
            rows.push(CalibRow {
                source: ctx.source.clone(),
                shape,
                threshold,
                miss: ratio(missed, relevant),
                pass_through: ratio(passed, negatives),
                mean_passed: ratio(relevant - missed + passed, questions.len()),
                relevant,
                negatives,
            });
        }
    }
    Ok(CalibReport { rows })
}
