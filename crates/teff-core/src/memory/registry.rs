//! Known errors by their text: what failed before and what fixed it.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::OptionalExtension;
use teff_store::{Db, new_id, now_ms, rows};

use crate::sha::sha256_hex;

const NORMAL_MAX: usize = 400;
const NORMAL_HEAD: usize = 120;
const NORMAL_JOIN: &str = " ... ";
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
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = text.chars().count();
    if count <= NORMAL_MAX {
        return text;
    }
    // The end of a long output holds the error: keep the start and the last characters.
    let tail = NORMAL_MAX - NORMAL_HEAD - NORMAL_JOIN.len();
    let head: String = text.chars().take(NORMAL_HEAD).collect();
    let rest: String = text.chars().skip(count - tail).collect();
    format!("{head}{NORMAL_JOIN}{rest}")
}

/// The registry key of a tool and a normalised error.
pub fn key(tool: &str, normalised: &str) -> String {
    sha256_hex(format!("{tool}\n{normalised}").as_bytes())
}

// [SOT:mem:failure-registry] Adds the error to the registry or raises its hits; answers the row before the change.
pub fn observe(db: &Db, seen: &Seen) -> Known {
    try_observe(db, seen).unwrap_or_else(|e| {
        warn(db, Some(seen.session.as_str()), &e);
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
    let (tool, owner) = (tool.to_string(), session.to_string());
    let open = db.write(move |tx| {
        let mut stmt = tx.prepare("SELECT key FROM failure_registry WHERE tool = ?1 AND last_session = ?2 AND fixed_at IS NULL")?;
        let keys = stmt.query_map((&tool, &owner), |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(keys)
    });
    match open {
        Ok(keys) => resolve_keys(db, &keys, head, files),
        Err(e) => warn(db, Some(session), &e),
    }
}

/// Records the fix of exactly these keys; a row that is already fixed is left as it is.
pub fn resolve_keys(db: &Db, keys: &[String], args_head: &str, files: &[String]) {
    if keys.is_empty() {
        return;
    }
    let text = fix_text(args_head, files);
    let (keys, now, changed) = (keys.to_vec(), now_ms(), !files.is_empty());
    let done = db.write(move |tx| {
        let mut stmt = tx.prepare(
            "UPDATE failure_registry
             SET fix = CASE WHEN ?1 OR fix IS NULL OR fix NOT LIKE 'changed %' THEN ?2 ELSE fix END, fixed_at = ?3
             WHERE key = ?4 AND fixed_at IS NULL",
        )?;
        for key in &keys {
            stmt.execute((changed, &text, now, key))?;
        }
        Ok(())
    });
    if let Err(e) = done {
        warn(db, None, &e);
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

/// A database error of the registry never fails the turn: it is stored with the other errors.
pub(crate) fn warn(db: &Db, session: Option<&str>, e: &dyn std::fmt::Display) {
    let row = rows::ErrorRow {
        id: new_id(),
        session_id: session.map(str::to_string),
        kind: "internal".into(),
        code: Some("failure-registry".into()),
        message: e.to_string(),
        context: None,
        created_at: now_ms(),
    };
    db.submit(move |tx| rows::insert_error(tx, &row));
}
