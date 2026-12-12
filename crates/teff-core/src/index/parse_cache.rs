//! One SQLite file shared by every project of the library: parsed files keyed by content hash.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Result;
use super::extract::{Extracted, extract};
use super::lang::Lang;

/// Changes whenever the output of `extract` changes; part of every entry key.
pub const EXTRACTOR_VERSION: u32 = 1;

/// What the extractor returned for one file: its symbols, calls and imports, or its parse error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extraction(pub(crate) Extracted);

impl Extraction {
    /// Runs the extractor over `source`.
    pub fn of(source: &str, lang: Lang) -> Extraction {
        Extraction(extract(source, lang))
    }
}

/// The entry key `<version>:<language>:<content hash>`; the hash is the SHA-256 hex of the file bytes.
pub fn key(version: u32, lang: Lang, content_hash: &str) -> String {
    format!("{version}:{}:{content_hash}", lang.as_str())
}

// [SOT:nav:parse-cache] The shared parse cache: entries by content hash, blob ids linked to hashes.
pub struct ParseCache;

impl ParseCache {
    /// Opens, creating it, the cache file at `path`; the tables are `entries (key, bytes)` and `blobs (blob, content_hash)`.
    pub fn open(_path: &Path) -> Result<ParseCache> {
        unimplemented!()
    }

    /// The extraction stored under `key`; a row that does not decode is a miss.
    pub fn get(&self, _key: &str) -> Option<Extraction> {
        unimplemented!()
    }

    /// Stores `value` under `key`, replacing any row; a failed write is dropped.
    pub fn put(&self, _key: &str, _value: &Extraction) {
        unimplemented!()
    }

    /// Records that git blob `blob` had content hash `content_hash` when read.
    pub fn link(&self, _blob: &str, _content_hash: &str) {
        unimplemented!()
    }

    /// The content hash linked to `blob`.
    pub fn lookup(&self, _blob: &str) -> Option<String> {
        unimplemented!()
    }
}
