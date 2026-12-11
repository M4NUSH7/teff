//! `teff memory eval-tier`: score the question set at tier T0 or T1 and name where each miss was lost.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Args;
use serde_json::Value;
use teff_core::memory::eval::EvalSet;
use teff_core::memory::recall::RecallIndex;
use teff_core::memory::tiers::{self, Tier};
use teff_core::session;
use teff_store::{Db, TeffHome};

/// `teff memory eval-tier` flags.
#[derive(Args, Debug)]
pub struct TierArgs {
    /// The tier to score: t0 or t1
    #[arg(long)]
    pub tier: String,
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

/// Why `eval-tier` stopped: a set or argument error is exit 2, anything else exit 1.
enum TierStop {
    Set(String),
    Other(String),
}

// [SOT:mem:eval-tier-cmd] Scores the project's own store at one tier.
pub fn run(args: TierArgs) -> ExitCode {
    let Some(tier) = Tier::parse(&args.tier) else {
        eprintln!("teff memory eval-tier: unknown tier {}; use t0 or t1", args.tier);
        return ExitCode::from(2);
    };
    match report_in(tier, args.set, args.json, args.against) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(TierStop::Set(e)) => {
            eprintln!("teff memory eval-tier: {e}");
            ExitCode::from(2)
        }
        Err(TierStop::Other(e)) => {
            eprintln!("teff memory eval-tier: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The tier table or JSON for the project around the current folder, with the earlier figures of `against`.
fn report_in(tier: Tier, set: Option<PathBuf>, json: bool, against: Option<PathBuf>) -> Result<String, TierStop> {
    let other = |e: String| TierStop::Other(e);
    let home = TeffHome::resolve().map_err(|e| other(e.to_string()))?;
    let launch = std::env::current_dir().map_err(|e| other(format!("cannot read the current folder: {e}")))?;
    let prepared = session::prepare_in(home, &launch).map_err(|e| other(e.to_string()))?;
    let (text, label) = super::memory::load_set(set).map_err(TierStop::Set)?;
    let questions = EvalSet::parse(&text).map_err(|e| TierStop::Set(e.at(&label)))?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| other(e.to_string()))?);
    let index = RecallIndex::new(db.clone(), prepared.settings.config.memory.recall.weights);
    let before = against.map(|path| same_store(&path, &db)).transpose()?;
    let report = match tier {
        Tier::T0 => tiers::run_t0(&questions, &db),
        Tier::T1 => tiers::run_t1(&questions, &index, &db),
    }
    .map_err(|e| other(format!("search failed: {e}")))?;
    if json {
        let mut value = report.to_json();
        if let Some((hits, n)) = before {
            value["before"] = serde_json::json!({ "hits": hits, "n": n });
        }
        return Ok(serde_json::to_string(&value).map_err(|e| other(e.to_string()))? + "\n");
    }
    let mut out = report.render();
    if let Some((hits, n)) = before {
        out.push_str(&format!("before: {hits}/{n}\n"));
    }
    Ok(out)
}

/// The hits and question count of an earlier report, refused when it came from another store.
fn same_store(path: &Path, db: &Db) -> Result<(u64, u64), TierStop> {
    let text = std::fs::read_to_string(path).map_err(|e| TierStop::Set(format!("{}: {e}", path.display())))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| TierStop::Set(format!("{}: not a JSON report: {e}", path.display())))?;
    let old = value
        .get("store_id")
        .and_then(Value::as_str)
        .ok_or_else(|| TierStop::Set(format!("{}: no store_id in the report", path.display())))?;
    let now = tiers::store_id(db).map_err(|e| TierStop::Other(e.to_string()))?;
    tiers::check_same_store(old, &now).map_err(TierStop::Set)?;
    let hits = value["overall"]["hits"].as_u64().unwrap_or_default();
    let n = value["overall"]["n"].as_u64().unwrap_or_default();
    Ok((hits, n))
}
