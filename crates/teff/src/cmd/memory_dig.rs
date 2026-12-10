//! `teff memory dig` and `teff memory reindex` (24/06).

use std::sync::Arc;

use clap::Args;
use teff_core::memory::dig::Ladder;
use teff_core::memory::recall::{RecallIndex, sources};
use teff_core::session::Prepared;
use teff_store::Db;

/// `teff memory dig <path|symbol> [--since D] [--grep W]` flags.
#[derive(Args, Debug)]
pub struct DigArgs {
    /// A path or a symbol
    pub target: String,
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub grep: Option<String>,
}

/// `teff memory reindex [--full]` flags.
#[derive(Args, Debug)]
pub struct ReindexArgs {
    /// Rebuild every source from scratch
    #[arg(long)]
    pub full: bool,
}

/// Each ladder step and its lines.
pub fn dig(args: DigArgs, prepared: &Prepared, db: Arc<Db>) -> Result<String, String> {
    let _ = db;
    let steps = Ladder::new(prepared.project.root.clone())
        .run(&args.target, args.since.as_deref(), args.grep.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(steps
        .into_iter()
        .map(|result| {
            let lines = if result.lines.is_empty() {
                "no matches".into()
            } else {
                result.lines.join("\n")
            };
            format!("{:?}:\n{lines}\n", result.step)
        })
        .collect())
}

/// One line per source.
pub fn reindex(args: ReindexArgs, prepared: &Prepared, db: Arc<Db>) -> Result<String, String> {
    let index = RecallIndex::new(db, prepared.settings.config.memory.recall.weights);
    let report = sources::reindex_all(
        &index,
        &prepared.project.root,
        &prepared.settings,
        args.full,
    )
    .map_err(|e| e.to_string())?;
    Ok(report.lines.join("\n") + "\n")
}
