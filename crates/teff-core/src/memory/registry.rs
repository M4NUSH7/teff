//! Known errors by their text: what failed before and what fixed it.

use std::path::{Path, PathBuf};

use teff_store::Db;

/// One failed tool result.
#[derive(Clone, Debug)]
pub struct Seen {
    pub session: String,
    pub turn: u32,
    pub tool: String,
    pub error: String,
    pub root: PathBuf,
}

/// The registry row before the change and the hits in this session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub sample: Option<String>,
    pub fix: Option<String>,
    pub hits: u32,
    pub session_hits: u32,
}

/// The error text without what changes between runs.
pub fn normalise(_tool: &str, _error: &str, _root: &Path) -> String {
    String::new()
}

/// The registry key of a tool and a normalised error.
pub fn key(_tool: &str, _normalised: &str) -> String {
    String::new()
}

// [SOT:mem:failure-registry] Adds the error to the registry or raises its hits; answers the row before the change.
pub fn observe(_db: &Db, _seen: &Seen) -> Known {
    Known::default()
}

/// Records what fixed the failures of this session once the same call passes.
pub fn resolve(_db: &Db, _session: &str, _tool: &str, _args_head: &str, _files: &[String]) {}
