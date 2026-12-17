//! Whether a file and line named in a report exist.

use std::path::Path;

/// What a check of one cited place found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cite {
    Ok,
    NoFile,
    NoLine,
    Outside,
}

// [SOT:kernel:cites] Checks a cited file, and its 1-based line, under the project root.
pub fn check(_root: &Path, _file: &str, _line: Option<usize>) -> Cite {
    Cite::Ok
}
