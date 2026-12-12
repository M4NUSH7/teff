//! `teff workflow new` and `teff workflow check`: write a workflow file that extends a base, and validate workflow files.

use std::path::Path;

/// The lines to print and the exit code: 0 when it worked, 1 when it refused or found a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

// [SOT:cmd:workflow] `new` writes `extends` only; `check` names file, line, key, the value found and what is accepted.
pub fn new(name: &str, from: &str, global: bool, home_root: &Path, project_root: &Path) -> Report {
    let _ = (name, from, global, home_root, project_root);
    unimplemented!()
}

/// Checks `file`, or every workflow file of the project folder then the global folder when none is given.
pub fn check(file: Option<&Path>, home_root: &Path, project_root: &Path) -> Report {
    let _ = (file, home_root, project_root);
    unimplemented!()
}
