//! `teff memory ask|failures|backfill|eval-tier|calibrate|eval-scribe|eval-inject`: parse, call the core, print (47-06b).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use clap::Args;
use serde_json::{Value, json};
use teff_core::context::date_utc;
use teff_core::memory::ask::{AskPipeline, AskRequest};
use teff_core::memory::backfill::{BackfillOpts, backfill as run_backfill};
use teff_core::memory::c2::generate_c2;
use teff_core::memory::c2_questions::{c2_questions, to_toml};
use teff_core::memory::eval_tiers::{self, EvalCtx, Stage, Tier};
use teff_core::memory::failures::{FailureFilter, failures_view};
use teff_core::memory::pipeline::DefaultPipeline;
use teff_core::memory::recall::{RecallIndex, sources};
use teff_core::memory::sieve::SieveCfg;
use teff_core::memory::verify::Verifier;
use teff_core::memory::{MemoryStore, cli_asker};
use teff_core::session::{self, Prepared};
use teff_core::sot::SotState;
use teff_store::{Db, TeffHome, now_ms};

const DEFAULT_SEED: u64 = 47;
const DEFAULT_SIZE: usize = 1000;

/// `teff memory ask QUESTION` flags.
#[derive(Args, Debug)]
pub struct AskArgs {
    /// The question; several words are joined with single spaces
    pub question: Vec<String>,
    /// A tag, alias, path or phrase that narrows the question
    #[arg(long)]
    pub scope: Option<String>,
    /// Only records at or after this date (YYYY-MM-DD or epoch milliseconds)
    #[arg(long)]
    pub since: Option<String>,
    /// Read every record instead of the candidates
    #[arg(long)]
    pub exhaustive: bool,
    /// One JSON object instead of the packet text
    #[arg(long)]
    pub json: bool,
}

/// `teff memory failures` flags.
#[derive(Args, Debug)]
pub struct FailuresArgs {
    /// A path or folder (ending in `/`) to look at; repeat for several
    #[arg(long = "path", value_name = "PATH")]
    pub paths: Vec<String>,
    /// How many days back (default: `memory.failures.days`)
    #[arg(long)]
    pub days: Option<u32>,
    /// A JSON array instead of one line per failure
    #[arg(long)]
    pub json: bool,
}

/// `teff memory backfill` flags.
#[derive(Args, Debug)]
pub struct BackfillArgs {
    /// Report what would be written and write nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Read at most this many design commits
    #[arg(long)]
    pub limit: Option<usize>,
}

/// `teff memory eval-tier` flags.
#[derive(Args, Debug)]
pub struct EvalTierArgs {
    /// The tier to score: t0, t1, t2, t3 or ta
    #[arg(long)]
    pub tier: String,
    /// The stage whose gates the run is held to: s0 to s4
    #[arg(long)]
    pub stage: Option<String>,
    /// The seed of a generated store
    #[arg(long)]
    pub seed: Option<u64>,
    /// The rows of a generated store: 1000, 5000 or 20000
    #[arg(long)]
    pub size: Option<usize>,
    /// The question set (default: the set built into teff)
    #[arg(long = "questions", id = "questions", value_name = "FILE")]
    pub set: Option<PathBuf>,
    /// One JSON object instead of the table
    #[arg(long)]
    pub json: bool,
    /// A report written earlier with --json; refused when it came from another store
    #[arg(long, value_name = "REPORT")]
    pub against: Option<PathBuf>,
}

/// The flags of `calibrate`, `eval-scribe` and `eval-inject`.
#[derive(Args, Debug)]
pub struct SeedArgs {
    /// The seed of the generated data
    #[arg(long)]
    pub seed: Option<u64>,
    /// One JSON object instead of the table
    #[arg(long)]
    pub json: bool,
}

/// The prepared project and its database, opened the way `teff memory check` opens them.
fn open() -> Result<(Prepared, Arc<Db>), String> {
    let home = TeffHome::resolve().map_err(|e| e.to_string())?;
    let launch = std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    let prepared = session::prepare_in(home, &launch).map_err(|e| e.to_string())?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?);
    Ok((prepared, db))
}

/// Prints `text`, adding the last newline when it has none.
fn emit(text: &str) {
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
}

/// One JSON value on one line, with the last newline.
fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map(|s| s + "\n").map_err(|e| e.to_string())
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `--since`: epoch milliseconds, or `YYYY-MM-DD` read as midnight UTC.
fn parse_since(text: &str) -> Result<i64, String> {
    if let Ok(ms) = text.parse::<i64>() {
        return Ok(ms);
    }
    let bad = || format!("invalid date `{text}`; use YYYY-MM-DD or epoch milliseconds");
    let parts: Vec<&str> = text.split('-').collect();
    let [y, m, d] = parts.as_slice() else { return Err(bad()) };
    let (Ok(y), Ok(m), Ok(d)) = (y.parse::<i64>(), m.parse::<i64>(), d.parse::<i64>()) else { return Err(bad()) };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_days = match m {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=12).contains(&m) || !(1..=month_days).contains(&d) {
        return Err(bad());
    }
    Ok(days_from_civil(y, m, d) * 86_400_000)
}

/// `YYYY-MM-DD` of an epoch-millisecond time.
fn day_of(ms: i64) -> String {
    date_utc(UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0)))
}

// [SOT:mem:cli] Asks the project's records and prints the packet; exit 2 for an empty question.
pub fn ask(args: AskArgs) -> ExitCode {
    let question = args.question.join(" ").trim().to_string();
    if question.is_empty() {
        eprintln!("teff memory ask: give a question");
        return ExitCode::from(2);
    }
    let since = match args.since.as_deref().map(parse_since).transpose() {
        Ok(since) => since,
        Err(e) => {
            eprintln!("teff memory ask: {e}");
            return ExitCode::from(2);
        }
    };
    match ask_in(AskRequest { question, scope: args.scope, since, exhaustive: args.exhaustive }, args.json) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory ask: {e}");
            ExitCode::from(1)
        }
    }
}

/// The packet text with the fallback line, or the JSON object; both end in a newline.
fn ask_in(request: AskRequest, json: bool) -> Result<String, String> {
    let (prepared, db) = open()?;
    let config = &prepared.settings.config;
    let root = prepared.project.root.clone();
    let index = Arc::new(RecallIndex::new(db.clone(), config.memory.recall.weights).with_floor(config.memory.recall.floor));
    index.reindex(false).map_err(|e| e.to_string())?;
    let sot = Arc::new(SotState::load(root.clone(), Some(db.clone())));
    let asker = cli_asker(&prepared, db.clone());
    let pipeline = DefaultPipeline::new(
        db.clone(),
        root.clone(),
        index,
        sot,
        asker.clone(),
        Arc::new(Verifier::new(db.clone(), root)),
        SieveCfg::from_settings(&prepared.settings),
        config.memory.exhaustive_max_cards as usize,
    );
    let answer = pipeline.ask(&request, config.context.memory_budget as usize)?;
    if json {
        let items: Vec<Value> = answer
            .packet
            .items
            .iter()
            .map(|i| json!({"id": i.id, "date": i.date, "kind": i.kind, "cite": i.cite, "commit": i.commit, "lines": i.lines}))
            .collect();
        let c = answer.packet.coverage;
        let value = json!({
            "no_record": answer.packet.no_record,
            "items": items,
            "coverage": {"searched": c.searched, "candidates": c.candidates, "passed": c.passed},
        });
        return Ok(format!("{value}\n"));
    }
    let mut text = answer.text.trim_end().to_string();
    text.push('\n');
    if !asker.as_ref().is_some_and(|a| a.has_model_tier()) {
        text.push_str("decisions: none configured (rule fallback)\n");
    }
    Ok(text)
}

pub fn failures(args: FailuresArgs) -> ExitCode {
    match failures_in(&args) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory failures: {e}");
            ExitCode::from(1)
        }
    }
}

fn failures_in(args: &FailuresArgs) -> Result<String, String> {
    let (prepared, db) = open()?;
    let filter = FailureFilter {
        paths: args.paths.clone(),
        days: args.days.unwrap_or(prepared.settings.config.memory.failures.days),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        now_ms: now_ms(),
    };
    let rows = failures_view(&db, &filter).map_err(|e| e.to_string())?;
    if args.json {
        let rows: Vec<Value> = rows
            .iter()
            .map(|r| json!({"date": day_of(r.at), "tool": r.tool, "path": r.path, "error": r.error, "at": r.at, "version": r.version, "turn": r.turn_key}))
            .collect();
        return Ok(format!("{}\n", Value::Array(rows)));
    }
    if rows.is_empty() {
        return Ok("none\n".to_string());
    }
    let mut out = String::new();
    for r in &rows {
        let error: String = r.error.replace(['\r', '\n'], " ").chars().take(120).collect();
        out.push_str(&format!("{} {} {}: {}\n", day_of(r.at), r.tool, r.path, error));
    }
    Ok(out)
}

pub fn backfill(args: BackfillArgs) -> ExitCode {
    match backfill_in(&args) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("teff memory backfill: {e}");
            ExitCode::from(1)
        }
    }
}

fn backfill_in(args: &BackfillArgs) -> Result<String, String> {
    let (prepared, db) = open()?;
    // the rows must exist before they can be read: a full reindex of the history and git sources first
    let index = RecallIndex::new(db.clone(), prepared.settings.config.memory.recall.weights);
    sources::reindex_all(&index, &prepared.project.root, &prepared.settings, true).map_err(|e| e.to_string())?;
    let store = MemoryStore::new(db.clone()).with_root(prepared.project.root.clone());
    let opts = BackfillOpts { dry_run: args.dry_run, limit: args.limit };
    let r = run_backfill(&store, &db, &opts).map_err(|e| e.to_string())?;
    Ok(format!("read {}, written {}, duplicates {}, skipped {}\n", r.read, r.written, r.duplicates, r.skipped_not_design + r.skipped_no_source))
}

/// A generated store's folder, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One eval run's inputs; `ctx` is declared before `_scratch`, so the database closes before its folder is removed.
struct EvalRun {
    ctx: EvalCtx,
    _scratch: Option<Scratch>,
}

/// The context of an eval over `db` and `root`; a model asker only when a model tier is configured, else none (the keyword fallback).
fn base_ctx(prepared: &Prepared, db: Arc<Db>, root: PathBuf, seed: u64, size: usize, set: Option<PathBuf>) -> EvalCtx {
    let asker = cli_asker(prepared, db.clone()).filter(|a| a.has_model_tier());
    let source = if asker.is_some() { "model" } else { "none" }.to_string();
    EvalCtx { db, root, settings: Arc::new(prepared.settings.clone()), seed, size, set, source, padded: false, asker }
}

/// The project's store, or (with `size`) a generated C2 store in a temp folder with its questions written to a file unless `set` names one.
fn eval_run(seed: u64, size: Option<usize>, set: Option<PathBuf>) -> Result<EvalRun, String> {
    let (prepared, db) = open()?;
    let Some(size) = size else {
        let ctx = base_ctx(&prepared, db, prepared.project.root.clone(), seed, 0, set);
        return Ok(EvalRun { ctx, _scratch: None });
    };
    let dir = std::env::temp_dir().join(format!("teff-eval-{}-{seed}-{size}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let scratch = Scratch(dir.clone());
    let store = generate_c2(&dir.join("store"), seed, size)?;
    let set = match set {
        Some(path) => path,
        None => {
            let path = dir.join("set.toml");
            std::fs::write(&path, to_toml(&c2_questions(&store, 800))).map_err(|e| format!("{}: {e}", path.display()))?;
            path
        }
    };
    let ctx = base_ctx(&prepared, store.db.clone(), store.dir.clone(), seed, size, Some(set));
    Ok(EvalRun { ctx, _scratch: Some(scratch) })
}

/// `eval-tier`: t0 stays with the earlier runner; t1, t2, t3 and ta run `eval_tiers`; any other word is exit 2.
pub fn eval_tier(args: EvalTierArgs) -> ExitCode {
    let word = args.tier.clone();
    let tier = match word.as_str() {
        "t0" => {
            return super::memory_tier::run(super::memory_tier::TierArgs {
                tier: args.tier,
                set: args.set,
                json: args.json,
                against: args.against,
            });
        }
        "t1" => Tier::T1,
        "t2" => Tier::T2,
        "t3" => Tier::T3,
        "ta" => Tier::Ta,
        other => {
            eprintln!("teff memory eval-tier: unknown tier {other}; use t0, t1, t2, t3 or ta");
            return ExitCode::from(2);
        }
    };
    let stage = match args.stage.as_deref() {
        None => None,
        Some("s0") => Some(Stage::S0),
        Some("s1") => Some(Stage::S1),
        Some("s2") => Some(Stage::S2),
        Some("s3") => Some(Stage::S3),
        Some("s4") => Some(Stage::S4),
        Some(other) => {
            eprintln!("teff memory eval-tier: unknown stage {other}; use s0 to s4");
            return ExitCode::from(2);
        }
    };
    if args.size.is_some_and(|size| ![1000, 5000, 20000].contains(&size)) {
        eprintln!("teff memory eval-tier: --size is 1000, 5000 or 20000");
        return ExitCode::from(2);
    }
    if args.size.is_none() && args.set.is_none() {
        eprintln!("teff memory eval-tier: {word} needs --size N or --questions FILE");
        return ExitCode::from(2);
    }
    match tier_in(tier, stage, &args) {
        Ok((text, passed)) => {
            emit(&text);
            if passed { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(e) => {
            eprintln!("teff memory eval-tier: {e}");
            ExitCode::from(1)
        }
    }
}

fn tier_in(tier: Tier, stage: Option<Stage>, args: &EvalTierArgs) -> Result<(String, bool), String> {
    let run = eval_run(args.seed.unwrap_or(DEFAULT_SEED), args.size, args.set.clone())?;
    let report = match &args.against {
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let value: Value = serde_json::from_str(&text).map_err(|e| format!("{}: not a JSON report: {e}", path.display()))?;
            let previous = value
                .get("store_id")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{}: no store_id in the report", path.display()))?;
            eval_tiers::run_against(&run.ctx, tier, stage, previous)?
        }
        None => eval_tiers::run(&run.ctx, tier, stage)?,
    };
    let text = if args.json { to_json(&report)? } else { report.render() };
    Ok((text, report.gates_passed()))
}

/// `calibrate`, `eval-scribe` and `eval-inject`: the project's database, the seed and 1,000 rows (these evals generate their own scratch stores); exit 1 when a gate failed.
fn seeded(command: &str, args: &SeedArgs, eval: impl FnOnce(&EvalCtx) -> Result<(String, bool), String>) -> ExitCode {
    let result = open().and_then(|(prepared, db)| {
        let root = prepared.project.root.clone();
        eval(&base_ctx(&prepared, db, root, args.seed.unwrap_or(DEFAULT_SEED), DEFAULT_SIZE, None))
    });
    match result {
        Ok((text, passed)) => {
            emit(&text);
            if passed { ExitCode::SUCCESS } else { ExitCode::from(1) }
        }
        Err(e) => {
            eprintln!("teff memory {command}: {e}");
            ExitCode::from(1)
        }
    }
}

pub fn calibrate(args: SeedArgs) -> ExitCode {
    let json = args.json;
    seeded("calibrate", &args, |ctx| {
        let report = teff_core::memory::eval_calib::run(ctx)?;
        let text = if json { to_json(&report)? } else { report.render() };
        Ok((text, report.gates_passed()))
    })
}

pub fn eval_scribe(args: SeedArgs) -> ExitCode {
    let json = args.json;
    seeded("eval-scribe", &args, |ctx| {
        let report = teff_core::memory::eval_scribe::run(ctx)?;
        let text = if json { to_json(&report)? } else { report.render() };
        Ok((text, report.gates_passed()))
    })
}

pub fn eval_inject(args: SeedArgs) -> ExitCode {
    let json = args.json;
    seeded("eval-inject", &args, |ctx| {
        let report = teff_core::memory::eval_inject::run(ctx)?;
        let text = if json { format!("{}\n", report.to_json()) } else { report.render() };
        Ok((text, report.gates_passed()))
    })
}