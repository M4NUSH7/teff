//! Per-agent memory of what was read and searched, so a repeat becomes a pointer or a
//! different shape (plan section 25).

use std::collections::HashMap;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

pub type Hash = [u8; 32];

pub fn hash(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// What the log knows about one path.
#[derive(Clone, Debug)]
pub struct ReadEntry {
    hash: Hash,
    /// Whole-file reads of this content so far, pointers included.
    pub count: u32,
    /// Read number 1 was a shaped result.
    pub shaped: bool,
    /// The call and turn that last delivered the content in full or shaped.
    pub call: String,
    pub turn: u32,
}

#[derive(Default)]
pub struct ReadLog {
    entries: Mutex<HashMap<String, ReadEntry>>,
}

impl ReadLog {
    /// The entry for `path` when its content is unchanged.
    pub fn lookup(&self, path: &str, hash: &Hash) -> Option<ReadEntry> {
        let entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.get(path).filter(|e| e.hash == *hash).cloned()
    }

    /// Records read number `count` of `path`. `delivered` is true when the read gave the
    /// content (full or shaped) rather than a pointer.
    pub fn record(
        &self,
        path: &str,
        hash: Hash,
        count: u32,
        shaped: bool,
        delivered: Option<(&str, u32)>,
    ) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let previous = entries.get(path).filter(|e| e.hash == hash).cloned();
        let (call, turn) = match (delivered, previous) {
            (Some((c, t)), _) => (c.to_string(), t),
            (None, Some(p)) => (p.call, p.turn),
            (None, None) => (String::new(), 0),
        };
        entries.insert(
            path.to_string(),
            ReadEntry {
                hash,
                count,
                shaped,
                call,
                turn,
            },
        );
    }
}

#[derive(Default)]
pub struct SearchLog {
    counts: Mutex<HashMap<String, u32>>,
}

impl SearchLog {
    /// How many times this exact input has now been run (1 for the first).
    pub fn bump(&self, input_key: &str) -> u32 {
        let mut counts = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        let n = counts.entry(input_key.to_string()).or_insert(0);
        *n += 1;
        *n
    }
}
