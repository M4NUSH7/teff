//! Turns design commits, decision records and handoff sections already indexed as recall rows into imported memories (47-15).

use std::collections::BTreeSet;

use teff_store::Db;

use super::dedupe::InsertOutcome;
use super::hash::norm_sha;
use super::{MAX_CONTENT, MemoryStore, MemoryType, NewMemory, Result, Trust, VerifyState};

/// What one backfill run is asked to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillOpts {
    /// Count what would be written and write nothing.
    pub dry_run: bool,
    /// Stop after this many written rows, newest first.
    pub limit: Option<usize>,
}

/// What one backfill run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub read: usize,
    pub written: usize,
    pub duplicates: usize,
    pub skipped_not_design: usize,
    pub skipped_no_source: usize,
}

// [SOT:mem:backfill] Recall rows of commits, ADRs and handoffs become imported decisions that cite their source.
pub fn backfill(store: &MemoryStore, db: &Db, opts: &BackfillOpts) -> Result<BackfillReport> {
    db.flush()?;
    let rows: Vec<(String, i64, String, String)> = db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id, at, line, body FROM recall_rows
             WHERE id LIKE 'commit:%' OR id LIKE 'adr:%' OR id LIKE 'md:%'
             ORDER BY at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut report = BackfillReport::default();
    let mut seen = BTreeSet::new();
    for (id, _at, line, body) in rows {
        if opts.limit.is_some_and(|limit| report.written >= limit) {
            break;
        }
        let (content, why, source) = if let Some(rest) = id.strip_prefix("commit:") {
            report.read += 1;
            if rest.is_empty() {
                report.skipped_no_source += 1;
                continue;
            }
            if !is_design(&line) {
                report.skipped_not_design += 1;
                continue;
            }
            (line, first_sentence(&body), format!("commit:{rest}"))
        } else if let Some(rest) = id.strip_prefix("adr:") {
            report.read += 1;
            if rest.is_empty() {
                report.skipped_no_source += 1;
                continue;
            }
            (line, section_reason(&body), id.clone())
        } else if let Some(rest) = id.strip_prefix("md:") {
            let path = rest.split('#').next().unwrap_or_default();
            if !path.to_lowercase().contains("handoff") {
                continue;
            }
            report.read += 1;
            (line, None, path.to_string())
        } else {
            continue;
        };
        if store_one(store, db, opts, &content, why, source, &mut seen)? {
            report.written += 1;
        } else {
            report.duplicates += 1;
        }
    }
    Ok(report)
}

/// Stores one decision through `insert_unique`, or counts the duplicate a dry run would hit.
fn store_one(
    store: &MemoryStore,
    db: &Db,
    opts: &BackfillOpts,
    content: &str,
    why: Option<String>,
    source: String,
    seen: &mut BTreeSet<String>,
) -> Result<bool> {
    let content: String = content.chars().take(MAX_CONTENT).collect();
    if opts.dry_run {
        let sha = norm_sha(&content);
        if seen.contains(&sha) || stored(db, &sha)? {
            return Ok(false);
        }
        seen.insert(sha);
        return Ok(true);
    }
    let mut new = NewMemory::new(&content, MemoryType::Decision).by(super::ledger::Writer::Import);
    new.sources = vec![source];
    new.trust = Trust::Imported;
    new.verify = VerifyState::Unchecked;
    new.why = why;
    match store.insert_unique(new)? {
        InsertOutcome::Created(_) => Ok(true),
        InsertOutcome::Duplicate { .. } => Ok(false),
    }
}

/// Whether a live memory already holds this normalised text.
fn stored(db: &Db, sha: &str) -> Result<bool> {
    let found: i64 = db.read(|c| {
        Ok(c.query_row(
            "SELECT count(*) FROM memories WHERE norm_sha = ?1 AND deleted_at IS NULL",
            [sha],
            |r| r.get(0),
        )?)
    })?;
    Ok(found > 0)
}

/// Whether a commit subject names a design change by the conventional prefix or the first verb.
fn is_design(subject: &str) -> bool {
    let subject = subject.trim();
    if subject.chars().count() < 12 || subject.starts_with("Merge ") {
        return false;
    }
    if conventional(subject) {
        return true;
    }
    subject.split_whitespace().next().is_some_and(|word| {
        matches!(
            word.to_lowercase().as_str(),
            "add" | "replace" | "remove" | "drop" | "switch" | "move" | "split" | "merge" | "rewrite" | "introduce"
        )
    })
}

/// Whether the subject starts `feat`, `refactor` or `perf`, an optional scope and `!`, then `:`.
fn conventional(subject: &str) -> bool {
    ["feat", "refactor", "perf"].into_iter().any(|prefix| {
        let Some(rest) = subject.strip_prefix(prefix) else { return false };
        let rest = match rest.strip_prefix('(') {
            Some(after) => match after.find(')') {
                Some(end) => &after[end + 1..],
                None => return false,
            },
            None => rest,
        };
        rest.strip_prefix('!').unwrap_or(rest).starts_with(':')
    })
}

/// The first sentence of `body` (a stop followed by space or the end), at most 200 characters; none for an empty body.
fn first_sentence(body: &str) -> Option<String> {
    let text = body.trim();
    if text.is_empty() {
        return None;
    }
    // a stop inside a word or file name does not end the sentence
    let stop = |&(i, c): &(usize, char)| {
        matches!(c, '.' | '!' | '?') && text[i + 1..].chars().next().is_none_or(char::is_whitespace)
    };
    let end = text.char_indices().find(stop).map_or(text.len(), |(i, _)| i + 1);
    Some(text[..end].trim().chars().take(MAX_CONTENT).collect())
}

/// The first non-empty line under a `Decision` or `Context` heading, at most 200 characters.
fn section_reason(body: &str) -> Option<String> {
    let mut in_section = false;
    for line in body.lines() {
        if let Some(name) = heading_name(line) {
            in_section = name == "decision" || name == "context";
            continue;
        }
        if !in_section {
            continue;
        }
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        return Some(text.chars().take(MAX_CONTENT).collect());
    }
    None
}

/// The lower-cased text of a `#`, `##` heading line.
fn heading_name(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix('#')?;
    let rest = rest.trim_start_matches('#').strip_prefix(' ')?;
    Some(rest.trim().to_lowercase())
}