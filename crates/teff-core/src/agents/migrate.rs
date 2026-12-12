//! `teff agents migrate`: one agent file per `[agents.name]` table, loaded back and compared before the table goes.

use std::path::Path;

/// The lines to print and the exit code: 0 when every table moved or none existed, 1 when any was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

// [SOT:agents:migrate] Writes each table as a file, proves it by loading it back, then removes the table.
pub fn run(home_root: &Path, project_root: &Path, dry_run: bool) -> Report {
    let _ = (home_root, project_root, dry_run);
    unimplemented!()
}
