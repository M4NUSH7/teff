//! One structured call that turns a span of prompts, facts and diffs into memory rows (47-04a).

use std::collections::BTreeSet;

use serde_json::Value;
use teff_gate::judge::Redactor;
use teff_store::Db;

use super::dedupe::InsertOutcome;
use super::hash::norm_sha;
use super::keywords;
use super::{
    Filter, MAX_CONTENT, Memory, MemoryError, MemoryStore, MemoryType, NewMemory, Result, RunMark,
    Trust, VerifyState,
};
use crate::models::Models;
use crate::protocol::{Role, SessionId};
use crate::tokens;
use crate::utility::{self, Recorder, UtilityError};

/// Prompts one span reads.
const MAX_PROMPTS: usize = 30;
/// Tokens of one prompt sent to the model.
const PROMPT_TOKENS: usize = 1000;
/// Fact lines one span lists.
const MAX_FACTS: usize = 200;
/// Diff lines one span lists.
const MAX_DIFF: usize = 20;
/// Characters of a fact's error text.
const ERROR_CHARS: usize = 80;
/// Rows one reply may hold.
const MAX_ROWS: usize = 20;
/// Output tokens the call asks for.
const MAX_OUTPUT: u32 = 1500;
/// Memories the `recent:` list shows.
const RECENT: usize = 20;

const SYSTEM: &str = "You write durable project memories from one span of a coding session. Answer with only a JSON \
object {\"rows\": [{\"type\": \"fact\", \"content\": \"<=200 chars\", \"why\": \"<=200 chars or null\", \"supersedes\": null}]} \
and nothing else. type is one of fact, convention, preference, decision, user, reference. Write one row per decision \
made in the span and none for chatter. Write why from reasons that appear in the prompts or the facts only; a decision \
needs a why. Put an id from the recent list in supersedes only when a row reverses that memory.";

/// One user prompt of a span: its decision id, turn and text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanPrompt {
    pub decision_id: String,
    pub turn: u32,
    pub text: String,
}

/// What the scribe reads: the prompts after the mark, the tool facts of their turns and the commits since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeSpan {
    pub session: SessionId,
    pub turns: Vec<u32>,
    pub prompts: Vec<SpanPrompt>,
    pub facts: Vec<String>,
    pub diff: Vec<String>,
    pub paths: Vec<String>,
    pub last_decision: Option<String>,
}

/// One validated row of the scribe's reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeRow {
    pub kind: MemoryType,
    pub content: String,
    pub why: Option<String>,
    pub supersedes: Option<String>,
}

/// What one scribe call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScribeReport {
    pub created: usize,
    pub duplicates: usize,
    pub superseded: usize,
    pub rejected: usize,
    pub unverified: usize,
}

/// Why a scribe call stored nothing.
#[derive(Debug, thiserror::Error)]
pub enum ScribeError {
    /// No utility model is configured; the text is the hint to set one.
    #[error("{0}")]
    NoModel(String),
    /// The reply failed validation twice.
    #[error("the scribe reply was not usable: {0}")]
    Invalid(String),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

/// The longest head of `text` within `max` tokens.
fn head_tokens(text: &str, max: usize) -> String {
    let text: String = text.chars().take(max * 12).collect();
    if tokens::count(&text) <= max {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if tokens::count(&chars[..mid].iter().collect::<String>()) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect()
}

/// The prompts of `session` after the decision `mark` names (at most 30), their tool facts and the commits since.
pub fn load_span(db: &Db, session: &SessionId, mark: &RunMark) -> Result<ScribeSpan> {
    db.flush()?;
    let decisions = db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id, turn, input, created_at FROM prompts WHERE session_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([session.0.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let after = match &mark.through_decision {
        Some(id) => decisions.iter().position(|d| &d.0 == id).map_or(0, |i| i + 1),
        None => 0,
    };
    let picked: Vec<_> = decisions.into_iter().skip(after).take(MAX_PROMPTS).collect();
    let prompts: Vec<SpanPrompt> = picked
        .iter()
        .map(|(id, turn, text, _)| SpanPrompt {
            decision_id: id.clone(),
            turn: *turn,
            text: head_tokens(text, PROMPT_TOKENS),
        })
        .collect();
    let mut turns: Vec<u32> = picked.iter().map(|d| d.1).collect();
    turns.sort_unstable();
    turns.dedup();
    let mut facts: Vec<String> = Vec::new();
    let mut paths: Vec<String> = Vec::new();
    if !turns.is_empty() {
        let rows = db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT turn, tool, paths, exit_code, error FROM turn_facts
                 WHERE session_id = ?1 AND kind = 'tool' ORDER BY turn, seq",
            )?;
            let rows = stmt
                .query_map([session.0.as_str()], |r| {
                    Ok((
                        r.get::<_, u32>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i32>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        for (turn, tool, raw, exit, error) in rows {
            if !turns.contains(&turn) || facts.len() >= MAX_FACTS {
                continue;
            }
            let listed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            let mut line = format!("{turn} {} {}", tool.unwrap_or_else(|| "tool".into()), listed.join(","));
            if let Some(code) = exit {
                line.push_str(&format!(" exit {code}"));
            }
            if let Some(e) = error.filter(|e| !e.trim().is_empty()) {
                let one_line = e.split_whitespace().collect::<Vec<_>>().join(" ");
                line.push_str(&format!(" error {}", one_line.chars().take(ERROR_CHARS).collect::<String>()));
            }
            facts.push(line);
            paths.extend(listed);
        }
    }
    let mut diff: Vec<String> = Vec::new();
    if let Some(since) = picked.first().map(|d| d.3) {
        let rows = db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT sha, paths, subject FROM commits WHERE session_id = ?1 AND at >= ?2
                 ORDER BY at, sha LIMIT ?3",
            )?;
            let rows = stmt
                .query_map((session.0.as_str(), since, MAX_DIFF as i64), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        for (sha, raw, subject) in rows {
            let listed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            let short: String = sha.chars().take(8).collect();
            diff.push(format!("{short} {subject} ({} files)", listed.len()));
            paths.extend(listed);
        }
    }
    paths.sort();
    paths.dedup();
    Ok(ScribeSpan {
        session: session.clone(),
        turns,
        prompts,
        facts,
        diff,
        paths,
        last_decision: picked.last().map(|d| d.0.clone()),
    })
}

/// The rows of a JSON reply; the error names the first rule broken.
pub fn parse_reply(text: &str, known: &BTreeSet<String>) -> std::result::Result<Vec<ScribeRow>, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let rows = value
        .get("rows")
        .and_then(Value::as_array)
        .ok_or_else(|| "the reply has no rows array".to_string())?;
    if rows.len() > MAX_ROWS {
        return Err("more than 20 rows".to_string());
    }
    let types: Vec<&str> = MemoryType::ALL.iter().map(|t| t.as_str()).collect();
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, row) in rows.iter().enumerate() {
        let n = i + 1;
        let kind_text = row.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(kind) = MemoryType::parse(kind_text) else {
            return Err(format!("row {n}: type {kind_text} is not one of {}", types.join(", ")));
        };
        let content = row.get("content").and_then(Value::as_str).unwrap_or("");
        if content.trim().is_empty() {
            return Err(format!("row {n}: content is empty"));
        }
        let chars = content.chars().count();
        if chars > MAX_CONTENT {
            return Err(format!("row {n}: content has {chars} characters; the limit is {MAX_CONTENT}"));
        }
        let why = row.get("why").and_then(Value::as_str).filter(|w| !w.trim().is_empty());
        if kind == MemoryType::Decision && why.is_none() {
            return Err(format!("row {n}: why is required for a decision"));
        }
        if let Some(long) = why.filter(|w| w.chars().count() > MAX_CONTENT) {
            return Err(format!("row {n}: why has {} characters; the limit is {MAX_CONTENT}", long.chars().count()));
        }
        let supersedes = row.get("supersedes").and_then(Value::as_str);
        if let Some(old) = supersedes.filter(|s| !known.contains(*s)) {
            return Err(format!("row {n}: supersedes {old} is not in the recent list"));
        }
        if !seen.insert(norm_sha(content)) {
            continue;
        }
        out.push(ScribeRow {
            kind,
            content: content.to_string(),
            why: why.map(str::to_string),
            supersedes: supersedes.map(str::to_string),
        });
    }
    Ok(out)
}

/// Up to 20 live memories, newest first, one pass per tag without repeats.
fn recent_list(store: &MemoryStore, tags: &[String]) -> Result<Vec<Memory>> {
    let filters: Vec<Filter> = if tags.is_empty() {
        vec![Filter::default()]
    } else {
        tags.iter().map(|tag| Filter { tag: Some(tag.clone()), ..Filter::default() }).collect()
    };
    let mut out: Vec<Memory> = Vec::new();
    for filter in &filters {
        if out.len() >= RECENT {
            break;
        }
        for m in store.list(filter)? {
            if m.valid_to.is_some() || m.deleted_at.is_some() || out.iter().any(|o| o.id == m.id) {
                continue;
            }
            out.push(m);
            if out.len() >= RECENT {
                break;
            }
        }
    }
    Ok(out)
}

/// The user text: the prompts, the fact lines, the diff lines and the `recent:` list.
fn span_prompt(span: &ScribeSpan, recent: &[Memory]) -> String {
    let mut out = String::from("prompts:");
    for p in &span.prompts {
        out.push_str(&format!("\n- turn {}: {}", p.turn, p.text));
    }
    out.push_str("\n\nfacts:");
    if span.facts.is_empty() {
        out.push_str("\n(none)");
    }
    for f in &span.facts {
        out.push_str(&format!("\n- {f}"));
    }
    out.push_str("\n\ndiff:");
    if span.diff.is_empty() {
        out.push_str("\n(none)");
    }
    for d in &span.diff {
        out.push_str(&format!("\n- {d}"));
    }
    out.push_str("\n\nrecent:");
    if recent.is_empty() {
        out.push_str("\n(none)");
    }
    for m in recent {
        out.push_str(&format!("\n- {} {}", m.id, m.content));
    }
    out
}

fn scribe_error(e: UtilityError) -> ScribeError {
    match e {
        UtilityError::NoModel { hint, .. } => ScribeError::NoModel(hint),
        UtilityError::Invalid { detail } => ScribeError::Invalid(detail),
        other => ScribeError::Invalid(other.to_string()),
    }
}

// [SOT:mem:scribe] One utility call per span; rows go through insert_unique after the redactor.
pub async fn run_scribe(
    models: &dyn Models,
    store: &MemoryStore,
    span: &ScribeSpan,
    tags: &[String],
    redactor: Option<&dyn Redactor>,
) -> std::result::Result<ScribeReport, ScribeError> {
    if span.prompts.is_empty() {
        return Ok(ScribeReport::default());
    }
    let recent = recent_list(store, tags)?;
    let known: BTreeSet<String> = recent.iter().map(|m| m.id.clone()).collect();
    let prompt = span_prompt(span, &recent);
    let rec = Recorder { db: store.db(), session: &span.session, turn: 0 };
    let validate = |v: &Value| parse_reply(&v.to_string(), &known).map(|_| ());
    let value = utility::complete_json::<Value>(
        models,
        Role::Utility,
        SYSTEM,
        &prompt,
        MAX_OUTPUT,
        validate,
        Some(rec),
    )
    .await
    .map_err(scribe_error)?;
    let rows = parse_reply(&value.to_string(), &known).map_err(ScribeError::Invalid)?;
    let supported: BTreeSet<String> = span
        .prompts
        .iter()
        .map(|p| p.text.as_str())
        .chain(span.facts.iter().map(String::as_str))
        .chain(span.diff.iter().map(String::as_str))
        .flat_map(keywords)
        .collect();
    let mut sources: Vec<String> = span
        .turns
        .iter()
        .take(RECENT)
        .map(|turn| format!("turn:{}:{turn}", span.session.0))
        .collect();
    sources.extend(span.prompts.iter().map(|p| format!("dec:{}", p.decision_id)));
    let mut report = ScribeReport::default();
    for row in rows {
        let content = match redactor {
            Some(r) => r.redact(&row.content),
            None => row.content,
        };
        let why = row.why.map(|w| match redactor {
            Some(r) => r.redact(&w),
            None => w,
        });
        let verify = match why.as_deref() {
            Some(w) if !keywords(w).is_empty() && keywords(w).iter().all(|k| !supported.contains(k)) => VerifyState::Unverified,
            _ => VerifyState::Unchecked,
        };
        let mut new = NewMemory::new(&content, row.kind).by(super::ledger::Writer::Scribe);
        new.sources = sources.clone();
        new.supersedes = row.supersedes.clone();
        new.sot_tags = tags.to_vec();
        new.trust = Trust::Model;
        new.compiled = true;
        new.verify = verify;
        new.why = why;
        match store.insert_unique(new) {
            Ok(InsertOutcome::Created(_)) => {
                report.created += 1;
                if row.supersedes.is_some() {
                    report.superseded += 1;
                }
                if verify == VerifyState::Unverified {
                    report.unverified += 1;
                }
            }
            Ok(InsertOutcome::Duplicate { .. }) => report.duplicates += 1,
            Err(_) => report.rejected += 1,
        }
    }
    Ok(report)
}