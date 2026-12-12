//! Turns design commits, decision records and handoff sections already indexed as recall rows into imported memories (47-15).

use teff_store::Db;

use super::{MemoryStore, Result};

/// What one backfill run is asked to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillOpts {
    /// Count what would be written and write nothing.
    pub dry_run: bool,
    /// Stop after this many written rows, newest first.
    pub limit: Option<usize>,
}

/// What one backfill run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub read: usize,
    pub written: usize,
    pub duplicates: usize,
    pub skipped_not_design: usize,
    pub skipped_no_source: usize,
}

// [SOT:mem:backfill] Recall rows of commits, ADRs and handoffs become imported decisions that cite their source.
pub fn backfill(_store: &MemoryStore, _db: &Db, _opts: &BackfillOpts) -> Result<BackfillReport> {
    unimplemented!("47-15: backfill")
}
