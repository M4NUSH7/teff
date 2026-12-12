//! Candidates for recall: tag, path, time and keyword channels with no top-k cut and no cap (47-08).

use std::collections::HashSet;

use rusqlite::params_from_iter;
use rusqlite::types::Value;
use teff_store::Db;

use super::keywords::{has_short_word, keywords_with};
use super::recall::{Filters, MatchOpts, Query, RecallIndex};
use super::route::Routed;
use super::{MemoryError, Result};

/// The ids the four channels found, deduplicated in channel order, and how many each channel added first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidates {
    pub ids: Vec<String>,
    /// Counts in channel order: tag, path, time, keyword.
    pub by_channel: [usize; 4],
}

impl Candidates {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// No top-k cut and no cap: the limit is a way to say unbounded and is never reached.
const UNBOUNDED: usize = 1_000_000;

/// The same reading `sot::compile` gives a glob: `/` separators, no leading `./`.
fn normalize(glob: &str) -> String {
    glob.replace('\\', "/").trim_start_matches("./").to_string()
}

/// The text of a glob before its first wildcard, the literal prefix the SQL narrows by.
fn literal_prefix(glob: &str) -> &str {
    let end = glob.find(['*', '?', '[', '{']).unwrap_or(glob.len());
    &glob[..end]
}

/// A glob with no wildcard, or ending in `/`, also matches every path that starts with its text.
fn prefix_pattern(glob: &str) -> bool {
    glob.ends_with('/') || !glob.contains(['*', '?', '[', '{'])
}

// [SOT:mem:candidates] Four channels over the recall rows; no top-k and no cap.
pub fn gather(index: &RecallIndex, db: &Db, routed: &Routed, question: &str) -> Result<Candidates> {
    let scope = &routed.scope;
    let mut channels: [Vec<String>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    for tag in &scope.tags {
        let filters = Filters { sot: Some(tag.clone()), ..Filters::default() };
        let q = Query { filters, limit: UNBOUNDED, ..Query::default() };
        channels[0].extend(index.query(&q)?.into_iter().map(|hit| hit.id));
    }

    if !scope.paths.is_empty() {
        let globs = crate::sot::compile(&scope.paths).map_err(MemoryError::Invalid)?;
        let normalized: Vec<String> = scope.paths.iter().map(|p| normalize(p)).collect();
        let prefixes: Vec<&str> = normalized.iter().filter(|p| prefix_pattern(p)).map(String::as_str).collect();
        let parts: Vec<&str> = normalized.iter().map(|_| "instr(' ' || r.keys_path, ' ' || ?) > 0").collect();
        let args: Vec<Value> = normalized.iter().map(|p| Value::Text(literal_prefix(p).to_string())).collect();
        let filter: String = format!(" AND ({})", parts.join(" OR "));
        let sql = format!(
            "SELECT r.id, r.kind, r.at, r.keys_path, r.keys_tag, r.line
             FROM recall_rows r WHERE 1 = 1{filter} ORDER BY r.at DESC, r.id DESC"
        );
        db.flush()?;
        let found = db.read(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), |r| Ok((r.get(0)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })?;
        channels[1].extend(found.into_iter().filter_map(|(id, path)| {
            let tokens: Vec<&str> = path.split_whitespace().collect();
            let hit = tokens.iter().any(|token| globs.is_match(*token))
                || prefixes.iter().any(|p| tokens.iter().any(|token| token.starts_with(*p)));
            hit.then_some(id)
        }));
    }

    if scope.since.is_some() || scope.until.is_some() {
        let filters = Filters { since: scope.since, until: scope.until, ..Filters::default() };
        let q = Query { filters, limit: UNBOUNDED, ..Query::default() };
        channels[2].extend(index.query(&q)?.into_iter().map(|hit| hit.id));
    }

    let short = if has_short_word(question) { index.short_keys()? } else { Default::default() };
    let words = keywords_with(question, &|w| short.contains(w));
    if !words.is_empty() {
        let q = Query { words, limit: UNBOUNDED, ..Query::default() };
        channels[3].extend(index.query_with(&q, &MatchOpts::recall())?.into_iter().map(|hit| hit.id));
    }

    let mut out = Candidates::default();
    let mut seen: HashSet<String> = HashSet::new();
    for (slot, ids) in channels.into_iter().enumerate() {
        for id in ids {
            if seen.insert(id.clone()) {
                out.ids.push(id);
                out.by_channel[slot] += 1;
            }
        }
    }
    Ok(out)
}