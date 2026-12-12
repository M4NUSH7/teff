//! What every memory eval reads, and the tier runner: channels, packet, abstention, answers, gates and the loss table (47-17).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use teff_gate::ask::{Asker, scripted_counts};
use teff_store::Db;

use super::ask::{AskRequest, Trace};
use super::candidates::gather;
use super::cards::{all_cards, card_text};
use super::eval::{Category, EvalSet, Phrasing, Question, wilson};
use super::ids;
use super::keywords::keywords;
use super::pipeline::DefaultPipeline;
use super::recall::RecallIndex;
use super::route::route;
use super::sieve::SieveCfg;
use super::tiers::{LostAt, check_same_store, store_id};
use super::verify::Verifier;
use crate::config::Settings;
use crate::sot::SotState;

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

const fn floor(stage: Stage, tier: Tier, name: &'static str, metric: &'static str, min: f64) -> Gate {
    Gate { stage, tier, name, metric, min, at_most: false }
}

const fn ceiling(stage: Stage, tier: Tier, name: &'static str, metric: &'static str, max: f64) -> Gate {
    Gate { stage, tier, name, metric, min: max, at_most: true }
}

/// The gates of the plan, one row each.
pub const GATES: &[Gate] = &[
    floor(Stage::S0, Tier::T0, "s0 t0 gold ids reachable", "hit_rate", 1.0),
    floor(Stage::S1, Tier::T1, "s1 t1 hit rate", "hit_rate", 0.80),
    floor(Stage::S1, Tier::T1, "s1 t1 abstention", "abstention_rate", 10.0 / 15.0),
    floor(Stage::S2, Tier::T1, "s2 t1 hit rate", "hit_rate", 0.95),
    ceiling(Stage::S2, Tier::T1, "s2 t1 second-phrased gap in points", "second_gap", 5.0),
    floor(Stage::S3, Tier::T2, "s3 t2 hit rate", "hit_rate", 0.99),
    floor(Stage::S3, Tier::T2, "s3 t2 wilson lower bound", "wilson_lower", 0.98),
    floor(Stage::S3, Tier::Ta, "s3 ta abstention", "abstention_rate", 0.95),
    ceiling(Stage::S3, Tier::Ta, "s3 ta false memory", "false_memory_rate", 0.02),
    ceiling(Stage::S3, Tier::T2, "s3 t2 median ms", "median_ms", 1000.0),
    ceiling(Stage::S3, Tier::T2, "s3 t2 p95 ms", "p95_ms", 3000.0),
    floor(Stage::S4, Tier::T3, "s4 t3 correct", "hit_rate", 0.95),
    floor(Stage::S4, Tier::T3, "s4 t3 claims cited", "claims_cited", 1.0),
];

/// Room for the rounding of a figure computed from counts.
const SLACK: f64 = 1e-9;

/// The misses listed per stage.
const LISTED: usize = 20;

impl Gate {
    /// Whether `figure` passes; a figure that was not measured does not.
    fn holds(&self, figure: Option<f64>) -> bool {
        figure.is_some_and(|v| if self.at_most { v <= self.min + SLACK } else { v >= self.min - SLACK })
    }
}

fn gates_of(stage: Option<Stage>, tier: Tier) -> impl Iterator<Item = &'static Gate> {
    GATES.iter().filter(move |g| Some(g.stage) == stage && g.tier == tier)
}

/// Hits out of n questions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub hits: u32,
    pub n: u32,
}

impl Rate {
    fn count(&mut self, hit: bool) {
        self.n += 1;
        self.hits += u32::from(hit);
    }

    fn share(self) -> Option<f64> {
        (self.n > 0).then(|| f64::from(self.hits) / f64::from(self.n))
    }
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
        let mut out = String::new();
        let stage = self.stage.map_or_else(|| "-".to_string(), |s| format!("{s:?}").to_lowercase());
        let tier = format!("{:?}", self.tier).to_lowercase();
        let _ = writeln!(out, "source {}: tier {tier}, stage {stage}", self.source);
        let _ = writeln!(out, "store {} (seed {}, size {})", self.store_id, self.seed, self.size);
        let _ = writeln!(out, "{:<12} {:>5} {:>5}", "category", "hits", "n");
        for c in &self.categories {
            let _ = writeln!(out, "{:<12} {:>5} {:>5}", c.category.as_str(), c.rate.hits, c.rate.n);
        }
        for (name, rate) in [
            ("overall", self.score),
            ("author", self.author),
            ("second", self.second),
            ("abstention", self.abstention),
            ("false memory", self.false_memory),
            ("false abstention", self.false_abstention),
        ] {
            let share = rate.share().map_or_else(|| "-".to_string(), |v| format!("{:.1}%", v * 100.0));
            let _ = writeln!(out, "{name}: {} of {} ({share})", rate.hits, rate.n);
        }
        let _ = writeln!(out, "retrieval median {} ms, p95 {} ms", self.median_ms, self.p95_ms);
        let _ = writeln!(out, "decision calls {}, prompt tokens {}", self.decision_calls, self.prompt_tokens);
        for gate in gates_of(self.stage, self.tier) {
            let figure = self.figure(gate.metric);
            let verdict = if gate.holds(figure) { "pass" } else { "FAIL" };
            let value = figure.map_or_else(|| "not measured".to_string(), |v| format!("{v:.3}"));
            let bound = if gate.at_most { "<=" } else { ">=" };
            let _ = writeln!(out, "gate {}: {verdict} ({value}, needs {bound} {:.3})", gate.name, gate.min);
        }
        self.render_losses(&mut out);
        out
    }

    fn render_losses(&self, out: &mut String) {
        if self.lost.is_empty() {
            return;
        }
        let _ = write!(out, "{:<16}", "lost at");
        for category in Category::ALL {
            let _ = write!(out, " {:>10}", category.as_str());
        }
        let _ = writeln!(out);
        let stages: Vec<&str> =
            LostAt::ALL.into_iter().map(LostAt::as_str).filter(|s| self.lost.iter().any(|l| l.lost_at == *s)).collect();
        for &stage in &stages {
            let _ = write!(out, "{stage:<16}");
            for category in Category::ALL {
                let row = self.loss_table.iter().find(|r| r.lost_at == stage && r.category == category);
                let _ = write!(out, " {:>10}", row.map_or(0, |r| r.count));
            }
            let _ = writeln!(out);
        }
        for &stage in &stages {
            let ids: Vec<&str> =
                self.lost.iter().filter(|l| l.lost_at == stage).take(LISTED).map(|l| l.question.as_str()).collect();
            let _ = writeln!(out, "{stage}: {}", ids.join(" "));
        }
    }

    /// The figure a gate's `metric` names; `None` when this report did not measure it.
    fn figure(&self, metric: &str) -> Option<f64> {
        match metric {
            "hit_rate" => self.score.share(),
            "wilson_lower" => (self.score.n > 0).then(|| wilson(self.score.hits, self.score.n).0),
            "second_gap" => Some(100.0 * (self.author.share()? - self.second.share()?)),
            "abstention_rate" => self.abstention.share(),
            "false_memory_rate" => self.false_memory.share(),
            "median_ms" => Some(self.median_ms as f64),
            "p95_ms" => Some(self.p95_ms as f64),
            _ => None,
        }
    }

    /// Whether every gate of `stage` for this report's tier holds; a report with no stage has none to fail.
    pub fn gates_passed(&self) -> bool {
        gates_of(self.stage, self.tier).all(|g| g.holds(self.figure(g.metric)))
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

impl T3Score {
    /// Whether the S4 gates hold; `TierReport` carries no citation figure, so they are read here.
    pub fn gates_passed(&self) -> bool {
        gates_of(Some(Stage::S4), Tier::T3).all(|g| {
            let rate = if g.metric == "claims_cited" { self.claims_cited } else { self.correct };
            g.holds(rate.share())
        })
    }
}

// [SOT:mem:eval-tier] Runs one tier over the store of `ctx` and holds the report to the gates of `stage`; T2 asks with `settings.config.context.memory_budget` tokens.
pub fn run(ctx: &EvalCtx, tier: Tier, stage: Option<Stage>) -> Result<TierReport, String> {
    match tier {
        Tier::T0 => return Err("tier t0 runs through the t0/t1 runner".to_string()),
        Tier::T3 => return Err("tier t3 is scored from answers with score_t3".to_string()),
        Tier::T1 | Tier::T2 | Tier::Ta => {}
    }
    let set = load_set(ctx)?;
    let report = TierReport {
        tier,
        stage,
        source: ctx.source.clone(),
        store_id: store_id(&ctx.db).map_err(|e| e.to_string())?,
        size: ctx.size,
        seed: ctx.seed,
        ..TierReport::default()
    };
    let mut tally = Tally { report, categories: BTreeMap::new() };
    if tier == Tier::T1 {
        score_channels(ctx, &set, &mut tally)?;
    } else {
        score_packets(ctx, &set, &mut tally)?;
    }
    Ok(tally.finish())
}

/// `run`, refusing a store whose id is not `previous_store_id`.
pub fn run_against(
    ctx: &EvalCtx,
    tier: Tier,
    stage: Option<Stage>,
    previous_store_id: &str,
) -> Result<TierReport, String> {
    check_same_store(previous_store_id, &store_id(&ctx.db).map_err(|e| e.to_string())?)?;
    run(ctx, tier, stage)
}

fn load_set(ctx: &EvalCtx) -> Result<EvalSet, String> {
    let path = ctx.set.as_ref().ok_or_else(|| "no question set".to_string())?;
    let name = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{name}: {e}"))?;
    EvalSet::parse(&text).map_err(|e| e.at(&name))
}

/// The report being filled and its per-category counts.
struct Tally {
    report: TierReport,
    categories: BTreeMap<Category, Rate>,
}

impl Tally {
    /// Counts one question with gold ids; `lost` is `None` for a hit.
    fn gold(&mut self, q: &Question, lost: Option<LostAt>) {
        let hit = lost.is_none();
        self.report.score.count(hit);
        self.categories.entry(q.category).or_default().count(hit);
        match q.phrased_by {
            Phrasing::Author => self.report.author.count(hit),
            Phrasing::Second => self.report.second.count(hit),
        }
        if let Some(stage) = lost {
            let lost_at = stage.as_str().to_string();
            self.report.lost.push(Loss { question: q.id.clone(), category: q.category, lost_at });
        }
    }

    /// Counts one abstention question; `silent` when it was answered with no record.
    fn abstention(&mut self, silent: bool) {
        self.report.abstention.count(silent);
        self.report.false_memory.count(!silent);
    }

    fn finish(mut self) -> TierReport {
        self.report.categories =
            self.categories.into_iter().map(|(category, rate)| CategoryRate { category, rate }).collect();
        for stage in LostAt::ALL {
            for category in Category::ALL {
                let lost = self.report.lost.iter().filter(|l| l.lost_at == stage.as_str() && l.category == category);
                let count = lost.count() as u32;
                if count > 0 {
                    let lost_at = stage.as_str().to_string();
                    self.report.loss_table.push(LossCount { lost_at, category, count });
                }
            }
        }
        self.report
    }
}

/// The gold ids with the row ids they resolve to, and whether any of them resolves.
fn gold_forms(db: &Db, gold: &[String]) -> Result<(Vec<String>, bool), String> {
    let mut wanted = gold.to_vec();
    let mut written = false;
    for id in gold {
        if let Some(row) = ids::resolve(db, id).map_err(|e| e.to_string())? {
            written = true;
            wanted.push(row);
        }
    }
    Ok((wanted, written))
}

fn any_in(wanted: &[String], found: &[String]) -> bool {
    wanted.iter().any(|w| found.contains(w))
}

fn recall_index(ctx: &EvalCtx) -> RecallIndex {
    let recall = &ctx.settings.config.memory.recall;
    RecallIndex::new(ctx.db.clone(), recall.weights).with_floor(recall.floor)
}

/// T1: the gold id is one of the candidates of the rule-routed question.
fn score_channels(ctx: &EvalCtx, set: &EvalSet, tally: &mut Tally) -> Result<(), String> {
    let index = recall_index(ctx);
    let vocab = SotState::load(ctx.root.clone(), Some(ctx.db.clone())).snapshot();
    for q in &set.questions {
        let req = AskRequest { question: q.text.clone(), ..AskRequest::default() };
        let routed = route(None, &vocab, &req);
        let found = gather(&index, &ctx.db, &routed, &q.text).map_err(|e| e.to_string())?;
        if q.category == Category::Abstention {
            tally.abstention(found.is_empty());
            continue;
        }
        let (wanted, written) = gold_forms(&ctx.db, &q.gold)?;
        let lost = if any_in(&wanted, &found.ids) {
            None
        } else if written {
            Some(LostAt::NotACandidate)
        } else {
            Some(LostAt::NotWritten)
        };
        tally.gold(q, lost);
    }
    Ok(())
}

/// Whether the budgeted packet text still holds the record of `id`.
fn shows(text: &str, id: &str) -> bool {
    text.lines().any(|line| line.strip_prefix(id).is_some_and(|rest| rest.starts_with(" | ")))
}

/// The furthest stage any of the `wanted` rows reached, for a question whose packet text holds none.
fn lost_stage(wanted: &[String], trace: &Trace) -> LostAt {
    if any_in(wanted, &trace.kept) || any_in(wanted, &trace.in_packet) {
        LostAt::PacketCut
    } else if any_in(wanted, &trace.sieved) {
        LostAt::Passage
    } else if any_in(wanted, &trace.candidates) {
        LostAt::Sieve
    } else {
        LostAt::NotACandidate
    }
}

/// The value at `percent` of the sorted times (nearest rank), 0 with none.
fn percentile(sorted: &[u64], percent: usize) -> u64 {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted.get(rank.saturating_sub(1)).copied().unwrap_or(0)
}

/// T2 and TA: the whole pipeline; T2 leaves the abstention questions to TA.
fn score_packets(ctx: &EvalCtx, set: &EvalSet, tally: &mut Tally) -> Result<(), String> {
    let config = &ctx.settings.config;
    let sot = Arc::new(SotState::load(ctx.root.clone(), Some(ctx.db.clone())));
    let pipeline = DefaultPipeline::new(
        ctx.db.clone(),
        ctx.root.clone(),
        Arc::new(recall_index(ctx)),
        sot,
        ctx.asker.clone(),
        Arc::new(Verifier::new(ctx.db.clone(), ctx.root.clone())),
        SieveCfg::from_settings(&ctx.settings),
        config.memory.exhaustive_max_cards as usize,
    );
    let budget = config.context.memory_budget as usize;
    let counter = ctx.asker.as_deref().filter(|a| a.has_model_tier()).map(Asker::counter);
    let mut card_tokens: HashMap<String, usize> = HashMap::new();
    if let Some(count) = &counter {
        for card in all_cards(&ctx.db).map_err(|e| e.to_string())? {
            let tokens = count(&card_text(&card));
            card_tokens.insert(card.id, tokens);
        }
    }
    let asked_before = scripted_counts().0;
    let mut times = Vec::with_capacity(set.questions.len());
    for q in &set.questions {
        let abstention = q.category == Category::Abstention;
        if abstention && tally.report.tier == Tier::T2 {
            continue;
        }
        let req = AskRequest { question: q.text.clone(), ..AskRequest::default() };
        let started = Instant::now();
        let (answer, trace) = pipeline.ask_traced(&req, budget)?;
        times.push(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        if let Some(count) = &counter {
            let cards: usize = trace.searched.iter().filter_map(|id| card_tokens.get(id)).sum();
            tally.report.prompt_tokens += (cards + trace.searched.len() * count(&q.text)) as u64;
        }
        let silent = answer.packet.no_record;
        if abstention {
            tally.abstention(silent);
            continue;
        }
        tally.report.false_abstention.count(silent);
        let (wanted, written) = gold_forms(&ctx.db, &q.gold)?;
        let lost = if wanted.iter().any(|w| trace.in_packet.contains(w) && shows(&answer.text, w)) {
            None
        } else if written {
            Some(lost_stage(&wanted, &trace))
        } else {
            Some(LostAt::NotWritten)
        };
        tally.gold(q, lost);
    }
    times.sort_unstable();
    tally.report.median_ms = percentile(&times, 50);
    tally.report.p95_ms = percentile(&times, 95);
    tally.report.decision_calls = scripted_counts().0.saturating_sub(asked_before);
    Ok(())
}

fn row_line(db: &Db, id: &str) -> Result<Option<String>, String> {
    db.read(|c| Ok(c.query_row("SELECT line FROM recall_rows WHERE id = ?1", [id], |r| r.get(0)).optional()?))
        .map_err(|e| e.to_string())
}

/// Whether the answer's words cover at least 60% (rounded up) of the keywords of `line`.
fn covers(said: &HashSet<String>, line: &str) -> bool {
    let words = keywords(line);
    let found = words.iter().filter(|w| said.contains(*w)).count();
    !words.is_empty() && found >= (words.len() * 3).div_ceil(5)
}

/// The typed ids written in one claim.
fn typed_ids(claim: &str) -> impl Iterator<Item = &str> {
    claim
        .split(|c: char| c.is_whitespace() || "[](){}<>,;|'`\"".contains(c))
        .map(|token| token.trim_end_matches(['.', ':', '!', '?']))
        .filter(|token| ids::parse(token).is_some())
}

/// Scores supplied answers against the gold rows of `set` read from `db`.
pub fn score_t3(db: &Db, set: &EvalSet, items: &[AnsweredQuestion]) -> Result<T3Score, String> {
    db.flush().map_err(|e| e.to_string())?;
    let mut score = T3Score { rows: Vec::new(), correct: Rate::default(), claims_cited: Rate::default() };
    for item in items {
        let q = set
            .questions
            .iter()
            .find(|q| q.id == item.question_id)
            .ok_or_else(|| format!("unknown question id {}", item.question_id))?;
        let said: HashSet<String> = keywords(&item.answer).into_iter().collect();
        let mut correct = false;
        for id in &q.gold {
            if let Some(row) = ids::resolve(db, id).map_err(|e| e.to_string())?
                && let Some(line) = row_line(db, &row)?
            {
                correct |= covers(&said, &line);
            }
        }
        let mut cited = false;
        // A claim is one sentence or line of the answer.
        for claim in item.answer.lines().flat_map(|line| line.split(". ")) {
            let written: Vec<&str> = typed_ids(claim).collect();
            if written.is_empty() {
                continue;
            }
            let in_packet = written.iter().any(|id| item.packet_ids.iter().any(|p| p == id));
            score.claims_cited.count(in_packet);
            cited |= in_packet;
        }
        score.correct.count(correct);
        score.rows.push(T3Row { question_id: item.question_id.clone(), correct, cited });
    }
    Ok(score)
}
