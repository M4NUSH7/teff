//! Who wrote a memory row: the ledger answers whether a stored row came through teff.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use teff_store::{Db, now_ms};

use super::verify::{Cite, parse};
use crate::sha::sha256_hex;

/// Characters of the source quote a ledger row keeps.
const QUOTE_CHARS: usize = 200;

/// Who writes a memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Writer {
    User,
    Scribe,
    Compiler,
    Tool,
    Import,
    #[default]
    Unnamed,
}

impl Writer {
    /// The name stored in the ledger.
    pub fn name(self) -> &'static str {
        match self {
            Writer::User => "user",
            Writer::Scribe => "scribe",
            Writer::Compiler => "compiler",
            Writer::Tool => "tool",
            Writer::Import => "import",
            Writer::Unnamed => "unnamed",
        }
    }
}

/// Whether the ledger vouches for the stored row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    Yes,
    Changed,
    No,
}

// [SOT:mem:ledger] Whether the newest ledger row of a memory matches the stored content.
pub fn known(db: &Db, id: &str) -> Known {
    known_many(db, &[id]).get(id).copied().unwrap_or(Known::No)
}

/// The answer for each of `ids` that names a stored memory, from one read; a failed read answers `No` for all.
pub fn known_many(db: &Db, ids: &[&str]) -> HashMap<String, Known> {
    let read = db.read(|c| {
        let mut out = HashMap::new();
        for id in ids {
            if let Some(answer) = known_in(c, id)? {
                out.insert((*id).to_string(), answer);
            }
        }
        Ok(out)
    });
    read.unwrap_or_else(|_| ids.iter().map(|id| ((*id).to_string(), Known::No)).collect())
}

/// The record ids among `ids` that name a stored memory the ledger does not vouch for; other ids pass.
pub fn withheld(db: &Db, ids: &[String]) -> HashSet<String> {
    let keys: Vec<&str> = ids.iter().filter_map(|id| id.strip_prefix("mem:")).collect();
    if keys.is_empty() {
        return HashSet::new();
    }
    let answers = known_many(db, &keys);
    ids.iter()
        .filter(|id| id.strip_prefix("mem:").is_some_and(|key| answers.get(key).is_some_and(|a| *a != Known::Yes)))
        .cloned()
        .collect()
}

/// The answer for `id` on `c`; `None` when no memory has that id.
pub(super) fn known_in(c: &Connection, id: &str) -> rusqlite::Result<Option<Known>> {
    let newest = c
        .query_row(
            "SELECT m.content, m.created_at, l.action, l.content_sha, l.at
             FROM memories m
             LEFT JOIN memory_ledger l ON l.seq = (SELECT max(seq) FROM memory_ledger WHERE memory_id = m.id)
             WHERE m.id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((content, created, action, sha, at)) = newest else { return Ok(None) };
    Ok(Some(match (action, sha, at) {
        (Some(_), Some(sha), _) if sha == sha256_hex(content.as_bytes()) => Known::Yes,
        (Some(_), Some(_), _) => Known::Changed,
        // The migration's import row carries no hash: it vouches for rows that existed when it ran.
        (Some(action), None, Some(at)) if action == "import" && created / 1000 <= at / 1000 => Known::Yes,
        _ => Known::No,
    }))
}

/// Adds one ledger row inside the caller's transaction.
pub fn record(
    c: &Connection,
    id: &str,
    action: &str,
    writer: Writer,
    content: &str,
    sources: &[String],
    quote: Option<&str>,
) -> rusqlite::Result<()> {
    let (session, turn) = sources
        .iter()
        .find_map(|s| match parse(s) {
            Cite::Turn { session, turn, .. } => Some((session, turn)),
            _ => None,
        })
        .unzip();
    let quote: Option<String> = quote.map(|q| q.chars().take(QUOTE_CHARS).collect());
    c.execute(
        "INSERT INTO memory_ledger (memory_id, action, writer, session_id, turn, content_sha, quote, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, action, writer.name(), session, turn, sha256_hex(content.as_bytes()), quote, now_ms()],
    )?;
    Ok(())
}
