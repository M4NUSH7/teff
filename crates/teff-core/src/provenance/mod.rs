//! Which content became which, in which turn, and which commit took it in.

use std::path::Path;

use teff_store::Db;

use crate::links::Link;

mod hook;

/// One edit as it happened.
#[derive(Clone, Copy, Debug)]
pub struct Edit<'a> {
    /// Relative to the project root, with `/`.
    pub path: &'a str,
    /// `None` for a new file.
    pub before: Option<&'a [u8]>,
    pub after: &'a [u8],
    pub session: &'a str,
    pub turn: u32,
    pub call_id: &'a str,
    /// The prompt row of the turn.
    pub decision: Option<&'a str>,
    /// `mem:` ids in the prompt or opened in this turn.
    pub memories: &'a [String],
    /// `f:` and `src:` ids read in this turn before the change.
    pub reads: &'a [String],
}

/// One stored row of `changes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The id its links start from.
    pub id: String,
    pub path: String,
    /// Empty for a new file.
    pub blob_before: String,
    pub blob_after: String,
    pub session: String,
    pub turn: u32,
    pub call_id: String,
    /// Unix milliseconds.
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub change: Change,
    pub links: Vec<Link>,
}

// [SOT:prov:record] Writes one change and its recorded links.
pub fn record(db: &Db, root: &Path, edit: &Edit<'_>) -> teff_store::Result<()> {
    let _ = (db, root, edit);
    unimplemented!("54-06: record")
}

// [SOT:prov:match-commit] Links every unmatched change whose content is in the commit; `files` are (path, blob).
pub fn match_commit(db: &Db, commit: &str, files: &[(String, String)]) -> teff_store::Result<usize> {
    let _ = (db, commit, files);
    unimplemented!("54-06: match_commit")
}

/// The changes of a path, newest first.
pub fn of_file(db: &Db, path: &str) -> teff_store::Result<Vec<Entry>> {
    let _ = (db, path);
    unimplemented!("54-06: of_file")
}

/// The change that produced a content.
pub fn of_blob(db: &Db, blob: &str) -> teff_store::Result<Option<Entry>> {
    let _ = (db, blob);
    unimplemented!("54-06: of_blob")
}
