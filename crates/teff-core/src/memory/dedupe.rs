//! Inserts a memory unless a live row already holds the same normalised text (47-16).

use super::Result;
use super::store::{MemoryStore, NewMemory};

/// What `insert_unique` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Created(String),
    Duplicate { existing: String, upgraded: bool },
}

impl MemoryStore {
    // [SOT:mem:dedupe] An equal normalised text is a duplicate; a duplicate raises trust and never lowers it.
    pub fn insert_unique(&self, new: NewMemory) -> Result<InsertOutcome> {
        let _ = new;
        unimplemented!("47-16: insert_unique")
    }

    /// The id the last `Created` or upgraded duplicate wrote.
    pub fn last_written(&self) -> Option<String> {
        unimplemented!("47-16: last_written")
    }
}
