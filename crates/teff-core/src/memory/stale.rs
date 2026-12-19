//! A memory about a symbol goes stale when the symbol's body changes.

use std::path::Path;

use teff_store::Db;

use super::recall::Hit;

// [SOT:memory:stale-pin] Keeps the body hashes of a new memory's symbols.
pub fn pin(_memory: &Db, _code: &Db, _root: &Path, _memory_id: &str, _symbols: &[String]) {}

// [SOT:memory:stale-check] Marks memories whose pinned symbols changed, clears it when they are back; the count marked.
pub fn check(_memory: &Db, _code: &Db, _root: &Path) -> usize {
    0
}

// [SOT:memory:stale-order] Puts stale rows below fresh ones and marks them.
pub fn order(_memory: &Db, _hits: &mut [Hit]) {}
