//! The stored form of one file's extraction, kept by blob id and extractor version.

use rusqlite::{OptionalExtension, params};

use super::parse_cache::{EXTRACTOR_VERSION, Extraction};
use super::{CodeIndex, Result};

/// The bytes a `facts` row holds.
pub fn encode(extraction: &Extraction) -> Vec<u8> {
    serde_json::to_vec(extraction).unwrap_or_default()
}

/// Reads bytes written by [`encode`]; anything else is a miss.
pub fn decode(bytes: &[u8]) -> Option<Extraction> {
    serde_json::from_slice(bytes).ok()
}

// [SOT:index:facts-by-blob] The extraction of one blob at the current extractor version.
pub fn facts_of(index: &CodeIndex, blob: &str) -> Result<Option<Extraction>> {
    let blob = blob.to_string();
    let stored: Option<Vec<u8>> = index.read(move |c| {
        Ok(c.query_row(
            "SELECT facts FROM facts WHERE blob = ?1 AND version = ?2",
            params![blob, EXTRACTOR_VERSION],
            |r| r.get(0),
        )
        .optional()?)
    })?;
    if let Some(found) = stored.as_deref().and_then(decode) {
        return Ok(Some(found));
    }
    unimplemented!("54-14: parse a blob that has no stored facts")
}
