//! What every memory eval reads: the database and root of the project or of a generated C2 store (47-17 adds the tier runner).

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use teff_gate::ask::Asker;
use teff_store::Db;

use super::eval::{Category, EvalSet};
use crate::config::Settings;

/// The inputs of one eval run; `db` and `root` are a project's or those of the C2 store of `seed` and `size`, and an eval never writes into `root`.
#[derive(Clone)]
pub struct EvalCtx {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub settings: Arc<Settings>,
    pub seed: u64,
    pub size: usize,
    /// A question set or recorded replies to use instead of the generated ones.
    pub set: Option<PathBuf>,
    /// The label the report prints its figures under.
    pub source: String,
    pub padded: bool,
    /// The decision asker under test; none runs the keyword fallback.
    pub asker: Option<Arc<Asker>>,
}

/// What a run exercises: reachability, candidates, the packet, the answer, abstention.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    T0,
    T1,
    T2,
    T3,
    Ta,
}

/// The stage of the plan whose gates a run is held to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    S0,
    S1,
    S2,
    S3,
    S4,
}

/// One gate: `metric` names a figure of the report of `tier` and `min` is the lowest value that passes, or the highest when `at_most`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    pub stage: Stage,
    pub tier: Tier,
    pub name: &'static str,
    pub metric: &'static str,
    pub min: f64,
    pub at_most: bool,
}

/// The gates of the plan, one row each.
pub const GATES: &[Gate] = &[];

/// Hits out of n questions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub hits: u32,
    pub n: u32,
}

/// The questions of one category that hit.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CategoryRate {
    pub category: Category,
    pub rate: Rate,
}

/// One missed question and the stage that lost it (`tiers::LostAt::as_str`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Loss {
    pub question: String,
    pub category: Category,
    pub lost_at: String,
}

/// How many misses were lost at one stage in one category.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LossCount {
    pub lost_at: String,
    pub category: Category,
    pub count: u32,
}

/// One scored run: the figures, the misses and the store they came from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TierReport {
    pub tier: Tier,
    pub stage: Option<Stage>,
    /// The label every figure is printed under.
    pub source: String,
    pub store_id: String,
    pub size: usize,
    pub seed: u64,
    /// Questions with gold ids that hit; abstention questions are not in it.
    pub score: Rate,
    pub categories: Vec<CategoryRate>,
    /// The same questions by phrasing.
    pub author: Rate,
    pub second: Rate,
    /// Abstention questions answered with no record.
    pub abstention: Rate,
    /// Abstention questions answered with records.
    pub false_memory: Rate,
    /// Questions with gold ids answered with no record.
    pub false_abstention: Rate,
    pub lost: Vec<Loss>,
    pub loss_table: Vec<LossCount>,
    pub median_ms: u64,
    pub p95_ms: u64,
    pub decision_calls: u64,
    pub prompt_tokens: u64,
}

impl TierReport {
    /// The figures under the source label, the loss table and the first misses of each stage.
    pub fn render(&self) -> String {
        unimplemented!("47-17: render")
    }

    /// Whether every gate of `stage` for this report's tier holds; a report with no stage has none to fail.
    pub fn gates_passed(&self) -> bool {
        unimplemented!("47-17: gates_passed")
    }
}

/// An answer read from a lead model and the ids of the packet it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsweredQuestion {
    pub question_id: String,
    pub answer: String,
    pub packet_ids: Vec<String>,
}

/// How one answer scored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T3Row {
    pub question_id: String,
    pub correct: bool,
    /// The answer holds a typed id that is in its packet.
    pub cited: bool,
}

/// The answers scored: correct and cited, per answer and as rates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T3Score {
    pub rows: Vec<T3Row>,
    pub correct: Rate,
    /// Claims with an id in the packet out of claims with any id.
    pub claims_cited: Rate,
}

// [SOT:mem:eval-tier] Runs one tier over the store of `ctx` and holds the report to the gates of `stage`; T2 asks with `settings.config.context.memory_budget` tokens.
pub fn run(_ctx: &EvalCtx, _tier: Tier, _stage: Option<Stage>) -> Result<TierReport, String> {
    unimplemented!("47-17: run")
}

/// `run`, refusing a store whose id is not `previous_store_id`.
pub fn run_against(_ctx: &EvalCtx, _tier: Tier, _stage: Option<Stage>, _previous_store_id: &str) -> Result<TierReport, String> {
    unimplemented!("47-17: run_against")
}

/// Scores supplied answers against the gold rows of `set` read from `db`.
pub fn score_t3(_db: &Db, _set: &EvalSet, _items: &[AnsweredQuestion]) -> Result<T3Score, String> {
    unimplemented!("47-17: score_t3")
}
