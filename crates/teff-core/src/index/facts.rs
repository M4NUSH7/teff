//! The stored form of one file's extraction, kept by blob id and extractor version.

use std::path::Path;

use rusqlite::{OptionalExtension, Transaction, params};

use super::lang::Lang;
use super::parse_cache::{EXTRACTOR_VERSION, Extraction, extract_cached};
use super::{CodeIndex, Result};

/// The bytes a `facts` row holds.
pub fn encode(extraction: &Extraction) -> Vec<u8> {
    serde_json::to_vec(extraction).unwrap_or_default()
}

/// Reads bytes written by [`encode`]; anything else is a miss.
pub fn decode(bytes: &[u8]) -> Option<Extraction> {
    serde_json::from_slice(bytes).ok()
}

/// The extraction stored for `blob` at the current extractor version, without parsing.
pub(crate) fn stored(index: &CodeIndex, blob: &str) -> Result<Option<Extraction>> {
    let blob = blob.to_string();
    let bytes: Option<Vec<u8>> = index.read(move |c| {
        Ok(c.query_row(
            "SELECT facts FROM facts WHERE blob = ?1 AND version = ?2",
            params![blob, EXTRACTOR_VERSION],
            |r| r.get(0),
        )
        .optional()?)
    })?;
    Ok(bytes.as_deref().and_then(decode))
}

/// Writes the extraction of one blob at the current extractor version.
pub(crate) fn put(
    tx: &Transaction,
    blob: &str,
    lang: Lang,
    extraction: &Extraction,
    at: i64,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO facts (blob, version, lang, facts, at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(blob, version) DO UPDATE SET lang = excluded.lang,
           facts = excluded.facts, at = excluded.at",
        params![blob, EXTRACTOR_VERSION, lang.as_str(), encode(extraction), at],
    )?;
    Ok(())
}

// [SOT:index:facts-by-blob] The extraction of one blob at the current extractor version.
pub fn facts_of(index: &CodeIndex, blob: &str) -> Result<Option<Extraction>> {
    if let Some(found) = stored(index, blob)? {
        return Ok(Some(found));
    }
    let Some((lang, bytes)) = source_of(index, blob)? else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&bytes);
    let hash = crate::sha::sha256_hex(&bytes);
    let cache = index.parse_cache.get().map(|c| &**c);
    let extracted = extract_cached(cache, &hash, lang, &text, &index.parses);
    if let Some(c) = cache {
        c.link(blob, &hash);
    }
    let extraction = Extraction(extracted);
    let owned = blob.to_string();
    let saved = extraction.clone();
    index.write(move |tx| put(tx, &owned, lang, &saved, teff_store::now_ms()))?;
    Ok(Some(extraction))
}

fn source_of(index: &CodeIndex, blob: &str) -> Result<Option<(Lang, Vec<u8>)>> {
    let wanted = blob.to_string();
    let places: Vec<(String, String)> = index.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT v.root, vf.path FROM view_files vf JOIN views v ON v.id = vf.view WHERE vf.blob = ?1",
        )?;
        let rows = stmt
            .query_map([wanted], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    for (root, path) in places {
        let Some(lang) = Lang::from_path(&path) else {
            continue;
        };
        let full = super::walk::abs(Path::new(&root), &path);
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        let format = crate::links::blob::object_format(Path::new(&root));
        if crate::links::blob::blob_of(&bytes, format) == blob {
            return Ok(Some((lang, bytes)));
        }
    }
    Ok(None)
}
