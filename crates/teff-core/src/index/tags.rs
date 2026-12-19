//! Positions of SOT tags, kept with each indexed file.

use rusqlite::Transaction;

use super::CodeIndex;

// [SOT:index:tags] The `(line, name)` of each tag in one file's text.
pub fn scan(_text: &str) -> Vec<(u32, String)> {
    Vec::new()
}

/// Replaces the tag rows of one path of a view; runs in the transaction that writes its symbols.
pub(crate) fn replace(_tx: &Transaction, _view: i64, _path: &str, _tags: &[(u32, String)]) -> teff_store::Result<()> {
    Ok(())
}

/// The rows `code find tag:<name>` prints.
pub fn find(_index: &CodeIndex, _tag: &str) -> std::result::Result<String, String> {
    unimplemented!("54-17: find by tag")
}
