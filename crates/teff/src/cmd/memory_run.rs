//! `teff memory ask|failures|backfill|eval-tier|calibrate|eval-scribe|eval-inject`: parse, call the core, print (47-06b).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

/// `teff memory ask QUESTION` flags.
#[derive(Args, Debug)]
#[allow(dead_code)] // stub: 47-06b reads every field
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
#[allow(dead_code)] // stub: 47-06b reads every field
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
#[allow(dead_code)] // stub: 47-06b reads every field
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
#[allow(dead_code)] // stub: 47-06b reads every field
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
#[allow(dead_code)] // stub: 47-06b reads every field
pub struct SeedArgs {
    /// The seed of the generated data
    #[arg(long)]
    pub seed: Option<u64>,
    /// One JSON object instead of the table
    #[arg(long)]
    pub json: bool,
}

// [SOT:mem:cli] Asks the project's records and prints the packet; exit 2 for an empty question.
pub fn ask(_args: AskArgs) -> ExitCode {
    unimplemented!("47-06b: ask")
}

pub fn failures(_args: FailuresArgs) -> ExitCode {
    unimplemented!("47-06b: failures")
}

pub fn backfill(_args: BackfillArgs) -> ExitCode {
    unimplemented!("47-06b: backfill")
}

/// The earlier runner keeps t0 and t1 until 47-06b moves them behind the new tier runner.
pub fn eval_tier(args: EvalTierArgs) -> ExitCode {
    match args.tier.as_str() {
        "t0" | "t1" => super::memory_tier::run(super::memory_tier::TierArgs {
            tier: args.tier,
            set: args.set,
            json: args.json,
            against: args.against,
        }),
        _ => unimplemented!("47-06b: eval_tier for t2, t3, ta and an unknown tier"),
    }
}

pub fn calibrate(_args: SeedArgs) -> ExitCode {
    unimplemented!("47-06b: calibrate")
}

pub fn eval_scribe(_args: SeedArgs) -> ExitCode {
    unimplemented!("47-06b: eval_scribe")
}

pub fn eval_inject(_args: SeedArgs) -> ExitCode {
    unimplemented!("47-06b: eval_inject")
}
