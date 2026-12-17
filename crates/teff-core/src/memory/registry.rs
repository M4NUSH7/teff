//! Known errors by their text: what failed before and what fixed it.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::OptionalExtension;
use teff_store::{Db, now_ms};

use crate::sha::sha256_hex;

const NORMAL_MAX: usize = 400;
const REMINDER_MAX: usize = 300;
const FIX_MAX: usize = 120;
const FILES_MAX: usize = 5;

/// One failed tool result.
#[derive(Clone, Debug)]
pub struct Seen {
    pub session: String,
    pub turn: u32,
    pub tool: String,
    pub error: String,
    pub root: PathBuf,
}

/// The registry row before the change; empty when the error is new or could not be stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub key: String,
    pub sample: Option<String>,
    pub fix: Option<String>,
    pub hits: u32,
    pub fixed_at: Option<i64>,
}

static ESCAPES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?|\x1b").expect("escape pattern"));
static UUID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}").expect("uuid pattern"));
static HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9a-fA-F]{8,}").expect("hex pattern"));
static DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9]+").expect("digits pattern"));

/// The error text without what changes between runs.
pub fn normalise(_tool: &str, error: &str, root: &Path) -> String {
    let mut text = ESCAPES.replace_all(error, "").into_owned();
    let root = root.to_string_lossy();
    let root = root.trim_end_matches(['/', '\\']);
    if root.len() > 1 {
        text = text.replace(&root.replace('\\', "/"), ".").replace(&root.replace('/', "\\"), ".");
    }
    let text = UUID.replace_all(&text, "#");
    let text = HEX.replace_all(&text, "#");
    let text = DIGITS.replace_all(&text, "#");
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(NORMAL_MAX).collect()
}

/// The registry key of a tool and a normalised error.
pub fn key(tool: &str, normalised: &str) -> String {
    sha256_hex(format!("{tool}\n{normalised}").as_bytes())
}

// [SOT:mem:failure-registry] Adds the error to the registry or raises its hits; answers the row before the change.
pub fn observe(db: &Db, seen: &Seen) -> Known {
    try_observe(db, seen).unwrap_or_else(|e| {
        warn(&e);
        Known::default()
    })
}

fn try_observe(db: &Db, seen: &Seen) -> teff_store::Result<Known> {
    let sample = normalise(&seen.tool, &seen.error, &seen.root);
    if sample.is_empty() {
        return Ok(Known::default());
    }
    let (key, tool, session, now) = (key(&seen.tool, &sample), seen.tool.clone(), seen.session.clone(), now_ms());
    db.write(move |tx| {
        let before = tx
            .query_row("SELECT sample, fix, hits, fixed_at FROM failure_registry WHERE key = ?1", [&key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, u32>(2)?, r.get::<_, Option<i64>>(3)?))
            })
            .optional()?;
        let Some((sample, fix, hits, fixed_at)) = before else {
            tx.execute(
                "INSERT INTO failure_registry (key, tool, sample, hits, sessions, last_session, first_at, last_at)
                 VALUES (?1, ?2, ?3, 1, 1, ?4, ?5, ?5)",
                (&key, &tool, &sample, &session, now),
            )?;
            return Ok(Known { key, ..Known::default() });
        };
        tx.execute(
            "UPDATE failure_registry SET hits = hits + 1, sessions = sessions + (last_session != ?2),
               last_session = ?2, last_at = ?3, fixed_at = NULL WHERE key = ?1",
            (&key, &session, now),
        )?;
        Ok(Known { key, sample: Some(sample), fix, hits, fixed_at })
    })
}

/// Records what fixed the failures of this session once the same call passes.
pub fn resolve(db: &Db, session: &str, tool: &str, args_head: &str, files: &[String]) {
    let head = if args_head.is_empty() { tool } else { args_head };
    let text = fix_text(head, files);
    let (tool, session, now, changed) = (tool.to_string(), session.to_string(), now_ms(), !files.is_empty());
    let done = db.write(move |tx| {
        tx.execute(
            "UPDATE failure_registry
             SET fix = CASE WHEN ?1 OR fix IS NULL OR fix NOT LIKE 'changed %' THEN ?2 ELSE fix END, fixed_at = ?3
             WHERE tool = ?4 AND last_session = ?5 AND fixed_at IS NULL",
            (changed, text, now, tool, session),
        )?;
        Ok(())
    });
    if let Err(e) = done {
        warn(&e);
    }
}

fn fix_text(head: &str, files: &[String]) -> String {
    if files.is_empty() {
        return format!("{head} passed on a retry");
    }
    let shown = files.iter().take(FILES_MAX).cloned().collect::<Vec<_>>().join(", ");
    let more = files.len().saturating_sub(FILES_MAX);
    let rest = if more > 0 { format!(" +{more}") } else { String::new() };
    format!("changed {shown}{rest}; then {head} passed")
}

/// The reminder for a known error with a fix on record; the stored text is quoted and cut.
pub fn reminder(known: &Known) -> Option<String> {
    let (sample, fix) = (known.sample.as_deref()?, known.fix.as_deref()?);
    let lead = if known.fixed_at.is_some() { "Seen before" } else { "Seen before, the recorded fix may no longer hold" };
    let lead = format!("{lead} ({} times): \"", known.hits);
    let fix: String = fix.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(FIX_MAX).collect();
    let tail = format!("\". What worked: {fix}");
    let room = REMINDER_MAX.saturating_sub(lead.chars().count() + tail.chars().count());
    let sample: String = sample.replace('"', "'").chars().take(room).collect();
    Some(format!("{lead}{sample}{tail}"))
}

/// A database error of the registry never fails the turn.
pub(crate) fn warn(e: &dyn std::fmt::Display) {
    eprintln!("failure registry: {e}");
}
