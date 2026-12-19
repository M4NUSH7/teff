//! The hook that records each change after a tool call.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

use futures_util::future::BoxFuture;
use rusqlite::OptionalExtension;
use serde_json::Value;
use teff_store::{Db, new_id, now_ms, rows};

use super::{ChangeRow, Edit, save};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::links::blob::{blob_of, object_format};
use crate::protocol::{CallId, SessionId, ToolStatus};
use crate::tool::FileDiff;

/// What the agent carries beside `HookEvent::PostTool`, which has no field for the file bytes.
struct Pending {
    diffs: Vec<FileDiff>,
    memories: Vec<String>,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn key(session: &SessionId, call: &CallId) -> String {
    let (session, call) = (&session.0, &call.0);
    format!("{session}\0{call}")
}

/// Stores the changed file bytes and the injected memory ids for the coming `PostTool` event.
pub(crate) fn stash(session: &SessionId, call: &CallId, diffs: &[FileDiff], memories: Vec<String>) {
    PENDING
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key(session, call), Pending { diffs: diffs.to_vec(), memories });
}

fn take(session: &SessionId, call: &CallId) -> Option<Pending> {
    PENDING.lock().unwrap_or_else(|p| p.into_inner()).remove(&key(session, call))
}

/// The `mem:` ids written in `text`, such as a packet's header lines.
pub(crate) fn memory_ids(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == ':' || c == '-' || c == '_')) {
            let Some(rest) = token.strip_prefix("mem:") else { continue };
            if rest.is_empty() || !rest.chars().any(|c| c.is_ascii_digit()) {
                continue;
            }
            if !out.iter().any(|id| id.as_str() == token) {
                out.push(token.to_string());
            }
        }
    }
    out
}

fn push_unique(out: &mut Vec<String>, id: String) {
    if !out.contains(&id) {
        out.push(id);
    }
}

/// The blob id of `path` at git `HEAD`; `None` when it is not a file tracked there.
fn head_blob(root: &Path, path: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["--literal-pathspecs", "ls-tree", "HEAD", "--"])
        .arg(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    // `<mode> <kind> <id>\t<path>`
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.split_whitespace().skip(1);
    parts.next().filter(|kind| *kind == "blob")?;
    parts.next().map(str::to_string)
}

/// `PostTool`: records every changed file of an `edit`, a `write` or a `shell` call.
pub struct ChangeRecord {
    db: Arc<Db>,
    root: PathBuf,
    logged: Mutex<HashSet<String>>,
}

impl ChangeRecord {
    pub fn new(db: Arc<Db>, root: PathBuf) -> Self {
        ChangeRecord {
            db,
            root,
            logged: Mutex::new(HashSet::new()),
        }
    }

    fn failed(&self, session: &SessionId, error: teff_store::StoreError) {
        let mut logged = self.logged.lock().unwrap_or_else(|p| p.into_inner());
        if !logged.insert(session.0.clone()) {
            return;
        }
        drop(logged);
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(session.0.clone()),
            kind: "store".into(),
            code: Some("provenance".into()),
            message: format!("change record failed: {error}"),
            context: None,
            created_at: now_ms(),
        };
        self.db.submit(move |tx| rows::insert_error(tx, &row));
    }

    fn decision(&self, session: &SessionId, turn: u32) -> Option<String> {
        let session_id = session.0.clone();
        self.db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT id FROM prompts WHERE session_id = ?1 AND turn = ?2 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    rusqlite::params![session_id, i64::from(turn)],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
            })
            .ok()
            .flatten()
    }

    fn reads(&self, session: &SessionId, turn: u32, call: &CallId) -> Vec<String> {
        let session_id = session.0.clone();
        let current = call.0.clone();
        self.db
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT tool, call_id, paths FROM turn_facts
                     WHERE session_id = ?1 AND turn = ?2 AND kind = 'tool' ORDER BY seq",
                )?;
                let rows = stmt.query_map(rusqlite::params![session_id, i64::from(turn)], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))
                })?;
                let mut out: Vec<String> = Vec::new();
                for row in rows {
                    let (tool, call_id, paths) = row?;
                    if call_id.as_deref() == Some(current.as_str()) {
                        continue;
                    }
                    let tool = tool.unwrap_or_default();
                    if !matches!(tool.as_str(), "read" | "code") {
                        continue;
                    }
                    let parsed: Vec<String> = serde_json::from_str(&paths).unwrap_or_default();
                    for path in parsed {
                        let id = if path.starts_with("f:") || path.starts_with("src:") {
                            path
                        } else {
                            format!("f:{path}")
                        };
                        push_unique(&mut out, id);
                    }
                }
                Ok(out)
            })
            .unwrap_or_default()
    }

    fn memories(&self, session: &SessionId, turn: u32, injected: &[String]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in injected {
            push_unique(&mut out, id.clone());
        }
        let session_id = session.0.clone();
        let calls: Vec<(String, Option<String>)> = self
            .db
            .read(move |c| {
                let mut stmt = c.prepare(
                    "SELECT input, output FROM tool_calls
                     WHERE session_id = ?1 AND turn = ?2 AND tool = 'memory' ORDER BY created_at, id",
                )?;
                let rows = stmt.query_map(rusqlite::params![session_id, i64::from(turn)], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap_or_default();
        for (input, output) in calls {
            if let Ok(value) = serde_json::from_str::<Value>(&input)
                && value.get("op").and_then(Value::as_str) == Some("open")
                && let Some(id) = value.get("id").and_then(Value::as_str)
            {
                let resolved = crate::memory::ids::resolve(&self.db, id).ok().flatten();
                let memory = match resolved {
                    Some(resolved) if resolved.starts_with("mem:") => Some(resolved),
                    _ if id.starts_with("mem:") => Some(id.to_string()),
                    _ => None,
                };
                if let Some(memory) = memory {
                    push_unique(&mut out, memory);
                }
            }
            if let Some(output) = output {
                for id in memory_ids(&output) {
                    push_unique(&mut out, id);
                }
            }
        }
        out
    }

    fn post_tool(&self, event: &HookEvent) {
        let HookEvent::PostTool {
            session,
            turn,
            call,
            tool,
            status,
            touched,
            ..
        } = event
        else {
            return;
        };
        let pending = take(session, call);
        if *status != ToolStatus::Ok {
            return;
        }
        let diffs = pending.as_ref().map(|p| p.diffs.as_slice()).unwrap_or(&[]);
        let shell = tool.as_str() == "shell";
        if diffs.is_empty() && (!shell || touched.is_empty()) {
            return;
        }
        let _ = self.db.flush();
        let decision = self.decision(session, *turn);
        let reads = self.reads(session, *turn, call);
        let injected = pending.as_ref().map(|p| p.memories.as_slice()).unwrap_or(&[]);
        let memories = self.memories(session, *turn, injected);
        let mut recorded: Vec<&str> = Vec::new();
        for diff in diffs {
            recorded.push(diff.path.as_str());
            let edit = Edit {
                path: diff.path.as_str(),
                before: (!diff.old.is_empty()).then_some(diff.old.as_bytes()),
                after: diff.new.as_bytes(),
                session: &session.0,
                turn: *turn,
                call_id: &call.0,
                decision: decision.as_deref(),
                memories: &memories,
                reads: &reads,
            };
            if let Err(e) = super::record(&self.db, &self.root, &edit) {
                self.failed(session, e);
                return;
            }
        }
        if shell {
            let format = object_format(&self.root);
            for path in touched {
                if recorded.contains(&path.as_str()) {
                    continue;
                }
                let path_owned = path.clone();
                let earlier = self
                    .db
                    .read(move |c| {
                        Ok(c.query_row(
                            "SELECT blob_after FROM changes WHERE path = ?1 ORDER BY at DESC, rowid DESC LIMIT 1",
                            [&path_owned],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?)
                    })
                    .ok()
                    .flatten();
                let before = earlier.or_else(|| head_blob(&self.root, path)).unwrap_or_default();
                let after = match std::fs::read(self.root.join(path)) {
                    Ok(bytes) => blob_of(&bytes, format),
                    // A deleted file gets a row only when it was there before the call.
                    Err(e) if e.kind() == ErrorKind::NotFound && !before.is_empty() => String::new(),
                    Err(_) => continue,
                };
                if let Err(e) = save(
                    &self.db,
                    ChangeRow {
                        path,
                        before,
                        after,
                        session: &session.0,
                        turn: *turn,
                        call_id: &call.0,
                        decision: decision.as_deref(),
                        memories: &memories,
                        reads: &reads,
                    },
                ) {
                    self.failed(session, e);
                }
            }
        }
    }
}

impl Hook for ChangeRecord {
    fn name(&self) -> &str {
        "change-record"
    }

    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::PostTool
    }

    fn run<'a>(&'a self, event: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            self.post_tool(event);
            HookReply::default()
        })
    }
}
