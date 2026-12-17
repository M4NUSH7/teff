//! What the harness asks memory for on its own: a path's first touch and a plan's paths (47-12).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::evidence::MemoryRef;
use teff_store::{Db, now_ms};

use super::failures::{FailureFilter, failures_view};
use super::ledger::withheld;
use crate::config::{MemoryMode, Settings};
use crate::gate::MemorySource;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::ToolStatus;

/// Characters of the path-touch line before the count of extras.
const LINE_CHARS: usize = 200;
/// Decision lines `plan_notes` returns.
const NOTES: usize = 5;
/// Days of failures `plan_notes` looks back, the window `MemoryStore::failures` uses.
const PLAN_DAYS: u32 = 30;

const DECISIONS_SQL: &str = "SELECT r.id, r.keys_path, r.line FROM recall_rows r
     WHERE r.keys_path <> '' AND (r.valid_to IS NULL OR r.valid_to > ?1)
       AND ((r.kind = 'memory' AND instr(' ' || r.keys_meta || ' ', ' decision ') > 0
             AND instr(' ' || r.keys_meta || ' ', ' status:fresh ') > 0)
            OR (substr(r.id, 1, 4) = 'adr:' AND instr(' ' || r.keys_meta || ' ', ' status:superseded ') = 0))
     ORDER BY r.at DESC, r.id DESC";

/// One recorded thing on a path: the id to ask about and its one line.
struct Hit {
    id: String,
    line: String,
}

/// True when a recall row's path `token` covers `path`, or the other way for a folder `path`.
fn covers(token: &str, path: &str) -> bool {
    token == path
        || (token.ends_with('/') && path.starts_with(token))
        || (path.ends_with('/') && token.starts_with(path))
}

/// Live decision memories and `adr:` rows whose paths match any of `paths`, newest first.
fn decisions(db: &Db, paths: &[String]) -> super::Result<Vec<Hit>> {
    db.flush()?;
    let rows = db.read(|c| {
        let mut stmt = c.prepare(DECISIONS_SQL)?;
        let rows = stmt.query_map([now_ms()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let covered: Vec<(String, String, String)> = rows
        .into_iter()
        .filter(|(_, keys, _)| keys.split_whitespace().any(|token| paths.iter().any(|p| covers(token, p))))
        .collect();
    // A memory the ledger does not vouch for is not named to the model.
    let ids: Vec<String> = covered.iter().map(|(id, _, _)| id.clone()).collect();
    let held = withheld(db, &ids);
    Ok(covered
        .into_iter()
        .filter(|(id, _, _)| !held.contains(id))
        .map(|(id, _, line)| Hit { id: id.strip_prefix("mem:").unwrap_or(&id).to_string(), line })
        .collect())
}

/// The failure lines `{tool} {path}: {error}` for `paths`, newest first, each with its `turn:` id.
fn failure_hits(db: &Db, paths: &[String], days: u32) -> super::Result<Vec<Hit>> {
    let filter = FailureFilter { paths: paths.to_vec(), days, version: Some(env!("CARGO_PKG_VERSION").to_string()), now_ms: now_ms() };
    Ok(failures_view(db, &filter)?
        .into_iter()
        .map(|r| Hit { id: format!("turn:{}", r.turn_key), line: format!("{} {}: {}", r.tool, r.path, r.error) })
        .collect())
}

// [SOT:mem:lookups] On the first touch of a path in a session, one line naming the decisions and failures recorded on it.
pub struct PathTouch {
    pub db: Arc<Db>,
    pub settings: Arc<Settings>,
    /// The paths already looked up, by session id.
    pub seen: Mutex<HashMap<String, HashSet<String>>>,
}

impl PathTouch {
    pub fn new(db: Arc<Db>, settings: Arc<Settings>) -> Self {
        PathTouch { db, settings, seen: Mutex::new(HashMap::new()) }
    }
}

impl Hook for PathTouch {
    fn name(&self) -> &str {
        "memory-path-touch"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::PostTool
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move { self.touch(ev) })
    }
}

impl PathTouch {
    /// The reply for one post-tool event: one line for the paths first touched in the session.
    fn touch(&self, ev: &HookEvent) -> HookReply {
        let none = HookReply::default();
        if self.settings.config.memory.mode != MemoryMode::Auto {
            return none;
        }
        let HookEvent::PostTool { session, status, error, paths, .. } = ev else { return none };
        if *status == ToolStatus::Denied || error.is_some() || paths.is_empty() {
            return none;
        }
        let new: Vec<String> = {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            let known = seen.entry(session.0.clone()).or_default();
            let mut once = HashSet::new();
            paths.iter().filter(|p| !known.contains(*p) && once.insert(p.as_str())).cloned().collect()
        };
        if new.is_empty() {
            return none;
        }
        let days = self.settings.config.memory.failures.days;
        let (decided, failed) = (decisions(&self.db, &new), failure_hits(&self.db, &new, days));
        // A failed lookup leaves the paths unmarked, so the next touch retries.
        if decided.is_ok() && failed.is_ok() {
            let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
            seen.entry(session.0.clone()).or_default().extend(new.iter().cloned());
        }
        let mut hits = decided.unwrap_or_default();
        hits.extend(failed.unwrap_or_default());
        let Some(first) = hits.first() else { return none };
        let mut line: String = format!("memory: {} {}", first.id, first.line).chars().take(LINE_CHARS).collect();
        if hits.len() > 1 {
            line.push_str(&format!(" ({} more: ask)", hits.len() - 1));
        }
        HookReply { context: Some(line), ..HookReply::default() }
    }
}

/// Up to five lines `contradicts ID: LINE` for live decisions on `paths`, newest first, then the failure lines for `paths`.
pub fn plan_notes(db: &Db, paths: &[String]) -> Vec<String> {
    let mut notes: Vec<String> = decisions(db, paths)
        .unwrap_or_default()
        .into_iter()
        .take(NOTES)
        .map(|h| format!("contradicts {}: {}", h.id, h.line))
        .collect();
    notes.extend(failure_hits(db, paths, PLAN_DAYS).unwrap_or_default().into_iter().map(|h| h.line));
    notes
}

/// A gate memory source that adds `plan_notes` to the failures of the source it wraps.
pub struct PlanMemory<M: MemorySource> {
    pub delegate: M,
    pub db: Arc<Db>,
}

impl<M: MemorySource> PlanMemory<M> {
    pub fn new(delegate: M, db: Arc<Db>) -> Self {
        PlanMemory { delegate, db }
    }
}

impl<M: MemorySource> MemorySource for PlanMemory<M> {
    fn candidates(&self, text: &str, n: usize) -> Vec<MemoryRef> {
        self.delegate.candidates(text, n)
    }

    fn failures(&self, paths: &[String]) -> Vec<String> {
        let mut lines = self.delegate.failures(paths);
        for note in plan_notes(&self.db, paths) {
            if !lines.contains(&note) {
                lines.push(note);
            }
        }
        lines
    }
}
