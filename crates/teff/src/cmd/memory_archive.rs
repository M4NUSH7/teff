//! `teff memory archive` (24/10).

use std::sync::Arc;

use clap::Args;
use teff_core::memory::archive::Archiver;
use teff_core::session::Prepared;
use teff_store::Db;

/// `teff memory archive [--dry-run] [--now]` flags.
#[derive(Args, Debug)]
pub struct ArchiveArgs {
    /// List what would move; change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Run even when the archive is not due
    #[arg(long)]
    pub now: bool,
}

/// One line per archived or listed file.
pub fn archive(args: ArchiveArgs, prepared: &Prepared, db: Arc<Db>) -> Result<String, String> {
    let archiver = Archiver::new(
        db,
        prepared.project.root.clone(),
        prepared.folder.clone(),
        Arc::new(prepared.settings.clone()),
    );
    let report = archiver.run(args.dry_run, args.now).map_err(|e| e.to_string())?;
    Ok(report.lines.iter().map(|line| format!("{line}\n")).collect())
}
