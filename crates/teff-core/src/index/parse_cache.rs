//! One SQLite file shared by every project of the library: parsed files keyed by content hash.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::IndexError;
use super::Result;
use super::extract::{Extracted, extract};
use super::lang::Lang;

/// Changes whenever the output of `extract` changes; part of every entry key.
pub const EXTRACTOR_VERSION: u32 = 2;

/// What the extractor returned for one file: its symbols, calls and imports, or its parse error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extraction(pub(crate) Extracted);

impl Extraction {
    /// Runs the extractor over `source`.
    pub fn of(source: &str, lang: Lang) -> Extraction {
        Extraction(extract(source, lang))
    }

    /// `(qualified name, body hash)` of every symbol, in source order.
    pub fn body_hashes(&self) -> Vec<(String, String)> {
        self.0.facts.symbols.iter().map(|s| (s.qualified.clone(), s.body_hash.clone())).collect()
    }
}

/// The entry key `<version>:<language>:<content hash>`; the hash is the SHA-256 hex of the file bytes.
pub fn key(version: u32, lang: Lang, content_hash: &str) -> String {
    format!("{version}:{}:{content_hash}", lang.as_str())
}

// [SOT:nav:parse-cache] The shared parse cache: entries by content hash, blob ids linked to hashes.
pub struct ParseCache {
    conn: Mutex<Connection>,
}

impl ParseCache {
    /// Opens, creating it, the cache file at `path`; the tables are `entries (key, bytes)` and `blobs (blob, content_hash)`.
    pub fn open(path: &Path) -> Result<ParseCache> {
        let bad =
            |e: rusqlite::Error| IndexError::Invalid(format!("parse cache {}: {e}", path.display()));
        let conn = Connection::open(path).map_err(bad)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(())).map_err(bad)?;
        conn.pragma_update(None, "busy_timeout", 5000).map_err(bad)?;
        conn.pragma_update(None, "synchronous", "NORMAL").map_err(bad)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (key TEXT PRIMARY KEY, bytes BLOB NOT NULL); \
             CREATE TABLE IF NOT EXISTS blobs (blob TEXT PRIMARY KEY, content_hash TEXT NOT NULL);",
        )
        .map_err(bad)?;
        Ok(ParseCache { conn: Mutex::new(conn) })
    }

    /// The extraction stored under `key`; a row that does not decode is a miss.
    pub fn get(&self, key: &str) -> Option<Extraction> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let bytes = conn
            .query_row("SELECT bytes FROM entries WHERE key = ?1", [key], |r| r.get::<_, Vec<u8>>(0))
            .optional()
            .ok()
            .flatten()?;
        serde_json::from_slice::<Extraction>(&bytes).ok()
    }

    /// Stores `value` under `key`, replacing any row; a failed write is dropped.
    pub fn put(&self, key: &str, value: &Extraction) {
        let Ok(bytes) = serde_json::to_vec(value) else {
            return;
        };
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute("INSERT OR REPLACE INTO entries (key, bytes) VALUES (?1, ?2)", params![key, bytes]);
    }

    /// Records that git blob `blob` had content hash `content_hash` when read.
    pub fn link(&self, blob: &str, content_hash: &str) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "INSERT OR REPLACE INTO blobs (blob, content_hash) VALUES (?1, ?2)",
            params![blob, content_hash],
        );
    }

    /// The content hash linked to `blob`.
    pub fn lookup(&self, blob: &str) -> Option<String> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.query_row("SELECT content_hash FROM blobs WHERE blob = ?1", [blob], |r| r.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
    }
}

/// `extract` through the cache: a hit costs no parse; a miss is counted in `parses`, parsed and stored.
pub(crate) fn extract_cached(
    cache: Option<&ParseCache>,
    hash: &str,
    lang: Lang,
    text: &str,
    parses: &AtomicU64,
) -> Extracted {
    let k = key(EXTRACTOR_VERSION, lang, hash);
    if let Some(hit) = cache.and_then(|c| c.get(&k)) {
        return hit.0;
    }
    parses.fetch_add(1, Ordering::Relaxed);
    let extracted = extract(text, lang);
    if let Some(c) = cache {
        c.put(&k, &Extraction(extracted.clone()));
    }
    extracted
}