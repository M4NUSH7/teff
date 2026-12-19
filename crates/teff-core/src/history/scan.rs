//! Reads commits into the `h_*` tables, newest first.

use crate::index::{CodeIndex, Result};

/// One step of the background read, or everything known about one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want<'a> {
    /// The next batch; waits while a turn runs.
    Step,
    Path(&'a str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Commits added by this call.
    pub commits: usize,
    /// The first full read has reached the root commit.
    pub done: bool,
}

// [SOT:history:scan] Adds commits to the history tables.
pub fn scan(_index: &CodeIndex, _want: Want<'_>) -> Result<ScanReport> {
    Ok(ScanReport::default())
}
