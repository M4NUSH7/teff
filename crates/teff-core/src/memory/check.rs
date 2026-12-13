//! `teff memory check`: missing writes and index lag, as counts and ids (24/04).

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use teff_store::Db;
use tokio::sync::mpsc::Sender;

use super::verify::{Cite, Verifier, parse};
use super::{MemoryError, Result};
use crate::protocol::Event;

/// One check: its name, the count of gaps and up to a few example ids; `None` count means `n/a`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckLine {
    pub name: String,
    pub count: Option<u64>,
    pub ids: Vec<String>,
    pub age_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    pub lines: Vec<CheckLine>,
}

impl CheckReport {
    /// Every count is zero (or `n/a`).
    pub fn clean(&self) -> bool {
        self.gaps() == 0
    }

    pub fn gaps(&self) -> u64 {
        self.lines.iter().filter_map(|l| l.count).sum()
    }

    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| {
                let count = line.count.map_or_else(|| "n/a".into(), |n| n.to_string());
                let age = line
                    .age_ms
                    .map_or_else(String::new, |ms| format!("; oldest {ms} ms"));
                let ids = if line.ids.is_empty() {
                    String::new()
                } else {
                    format!("; {}", line.ids.join(", "))
                };
                format!("{}: {count}{age}{ids}\n", line.name)
            })
            .collect()
    }

    pub fn json(&self) -> String {
        serde_json::json!({ "lines": self.lines }).to_string() + "\n"
    }
}

// [SOT:mem:check] every missing-write check of 06 section 5.3; SQL counts and one bounded git history read.
pub fn run_checks(db: &Db, root: &Path) -> Result<CheckReport> {
    run_checks_within(db, root, GIT_BUDGET)
}

/// Time the one git call may take.
const GIT_BUDGET: Duration = Duration::from_millis(1500);

/// As `run_checks`, with `git_budget` for the git call; a git timeout is a warning line, not an error.
pub fn run_checks_within(db: &Db, root: &Path, git_budget: Duration) -> Result<CheckReport> {
    run_checks_until(db, root, git_budget, None)
}

/// As `run_checks_within`, counting only rows with `created_at` at or before `cutoff`; `None` counts every row.
pub(crate) fn run_checks_until(db: &Db, root: &Path, git_budget: Duration, cutoff: Option<i64>) -> Result<CheckReport> {
    let until = cutoff.unwrap_or(i64::MAX);
    let history = git_commits(root, git_budget)?;
    let commits: Vec<String> = history
        .iter()
        .flatten()
        .map(|commit| commit.sha.clone())
        .collect();
    let mut changes = BTreeMap::new();
    for commit in history.iter().flatten() {
        for path in &commit.paths {
            changes
                .entry(path.clone())
                .and_modify(|at: &mut i64| *at = (*at).max(commit.at))
                .or_insert(commit.at);
        }
    }
    let markdown = history
        .as_ref()
        .map(|_| super::recall::sources::stale_markdown(root, &changes));
    let (mut lines, sources) = db.read(|c| {
        let mut lines = vec![sql_line(c, "turns_without_summary", &format!(
            "SELECT DISTINCT f.session_id || ':' || f.turn, NULL FROM turn_facts f
             LEFT JOIN turn_summaries s ON s.session_id = f.session_id AND s.turn = f.turn AND s.created_at <= {until}
             WHERE f.created_at <= {until} AND f.kind = 'tool' AND (s.session_id IS NULL OR s.model IS NULL)
             ORDER BY 1"))?];
        let mut stmt = c.prepare("SELECT sha FROM commits")?;
        let recorded = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<HashSet<_>>>()?;
        let first: Option<i64> = c.query_row("SELECT min(at) FROM commits", [], |r| r.get(0))?;
        // A commit teff made is one at or after the first `commits` row; no row yet means none (no trailer is written, ADR 0034).
        let missing: Vec<String> = history.iter().flatten()
            .filter(|commit| first.is_some_and(|first| commit.at >= first.div_euclid(1000) * 1000) && !recorded.contains(&commit.sha))
            .map(|commit| commit.sha.clone()).collect();
        if history.is_some() {
            lines.push(line("commits_without_row", missing));
        } else {
            lines.push(CheckLine { name: "commits_without_row".into(), ..CheckLine::default() });
            lines.push(CheckLine { name: "warning".into(), ids: vec!["git history timed out".into()], ..CheckLine::default() });
        }
        lines.push(sql_line(c, "decisions_without_understanding", &format!(
            "SELECT id, NULL FROM prompts WHERE created_at <= {until} AND (understanding IS NULL OR trim(understanding) = '') ORDER BY id"))?);
        lines.push(sql_line(c, "compile_decisions", &format!(
            "SELECT id, created_at FROM prompts
             WHERE created_at <= {until} AND id > coalesce((SELECT through_decision FROM compile_runs WHERE finished_at IS NOT NULL
                                  ORDER BY started_at DESC, id DESC LIMIT 1), '') ORDER BY id"))?);
        lines.push(sql_line(c, "compile_summaries", &format!(
            "SELECT s.session_id || ':' || s.turn, s.created_at FROM turn_summaries s
             WHERE s.created_at <= {until} AND s.status IN ('FAILURE', 'PARTIAL') AND (s.created_at > coalesce(
               (SELECT through_summary_at FROM compile_runs WHERE finished_at IS NOT NULL
                ORDER BY started_at DESC, id DESC LIMIT 1), -1)
               OR (s.created_at = (SELECT through_summary_at FROM compile_runs WHERE finished_at IS NOT NULL
                                  ORDER BY started_at DESC, id DESC LIMIT 1)
                   AND s.created_at >= (SELECT started_at FROM compile_runs WHERE finished_at IS NOT NULL
                                        ORDER BY started_at DESC, id DESC LIMIT 1)
                   AND NOT EXISTS (SELECT 1 FROM memories m, json_each(m.sources) j WHERE m.created_at <= {until} AND j.value = s.session_id || ':' || s.turn)
                   AND NOT EXISTS (SELECT 1 FROM agent_memory a, json_each(a.sources) j WHERE a.created_at <= {until} AND j.value = s.session_id || ':' || s.turn)))
             ORDER BY s.created_at, s.session_id, s.turn"))?);
        let indexed = c.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'recall_rows'", [], |_| Ok(()))
            .optional()?.is_some();
        // Lag is a source row with no recall row (by recall id), whoever indexed the others.
        for (label, table, id, recall_id, live) in [
            ("decisions", "prompts", "s.id", "'dec:' || s.id", ""),
            ("turn_summaries", "turn_summaries", "s.session_id || ':' || s.turn", "'turn:' || s.session_id || ':' || s.turn", ""),
            ("memories", "memories", "s.id", "'mem:' || s.id", "s.deleted_at IS NULL AND "),
            ("commits", "commits", "s.sha", "'commit:' || substr(s.sha, 1, 8)", ""),
        ] {
            let name = format!("index_{label}");
            // `commits` has no `created_at` column.
            let existed = if table == "commits" { String::new() } else { format!("s.created_at <= {until} AND ") };
            lines.push(if indexed {
                sql_line(c, &name, &format!(
                    "SELECT {id}, NULL FROM {table} s WHERE {existed}{live}NOT EXISTS (SELECT 1 FROM recall_rows r WHERE r.id = {recall_id}) ORDER BY s.rowid"
                ))?
            } else {
                CheckLine { name, ..CheckLine::default() }
            });
        }
        let mut stmt = c.prepare(&format!(
            "SELECT m.id, CAST(j.value AS TEXT),
               EXISTS(SELECT 1 FROM prompts d WHERE j.value = d.id OR j.value = 'dec:' || d.id)
               OR EXISTS(SELECT 1 FROM turn_summaries s WHERE j.value = s.session_id || ':' || s.turn
                         OR j.value = 'turn:' || s.session_id || ':' || s.turn),
               m.trust = 'user'
             FROM memories m LEFT JOIN json_each(CASE WHEN json_valid(m.sources) THEN m.sources ELSE '[]' END) j
             WHERE m.created_at <= {until} AND m.deleted_at IS NULL ORDER BY m.id"))?;
        let sources = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, bool>(2)?, r.get::<_, bool>(3)?)))?;
        let sources = sources.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((lines, sources))
    })?;
    // The sources are judged after the read, by the same checker a read of the memory uses.
    let verifier = Verifier::new(Arc::new(teff_store::Db::open(db.path())?), root.to_path_buf());
    let mut resolved = BTreeMap::new();
    for (id, source, in_db, user) in sources {
        let valid = in_db || user || source.as_deref().is_some_and(|source| source_exists(&verifier, source, &commits));
        *resolved.entry(id).or_insert(false) |= valid;
    }
    lines.push(line("memories_without_source", resolved.into_iter().filter_map(|(id, valid)| (!valid).then_some(id)).collect()));
    lines.push(markdown.map_or_else(
        || CheckLine { name: "markdown_summary_stale".into(), ..CheckLine::default() },
        |ids| line("markdown_summary_stale", ids),
    ));
    Ok(CheckReport { lines })
}

fn line(name: &str, ids: Vec<String>) -> CheckLine {
    CheckLine {
        name: name.into(),
        count: Some(ids.len() as u64),
        ids,
        age_ms: None,
    }
}

fn sql_line(c: &Connection, name: &str, sql: &str) -> teff_store::Result<CheckLine> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
    })?;
    let mut ids = Vec::new();
    let mut oldest = None;
    for row in rows {
        let (id, at) = row?;
        ids.push(id);
        if let Some(at) = at {
            oldest = Some(oldest.map_or(at, |old: i64| old.min(at)));
        }
    }
    let mut result = line(name, ids);
    result.age_ms = oldest.map(|at| teff_store::now_ms().saturating_sub(at).max(0) as u64);
    Ok(result)
}

// [SOT:mem:check] A source exists when the verifier resolves it; a git read that gave no verdict is not a gap.
fn source_exists(verifier: &Verifier, source: &str, commits: &[String]) -> bool {
    // `init` is the built-in source of the memories `teff init` writes.
    if source == "init" {
        return true;
    }
    match parse(source) {
        Cite::Opaque => false,
        Cite::Commit(sha) if sha.len() >= 7 && commits.iter().any(|candidate| candidate.starts_with(&sha)) => true,
        // Git answers these two kinds; no answer (it ran out of time) leaves them unjudged.
        cite @ (Cite::Commit(_) | Cite::Path { .. }) => verifier.check(&cite) != Some(false),
        cite => verifier.check(&cite) == Some(true),
    }
}

/// Every commit of the repository with its committer time in seconds; `None` when git ran out of `budget`.
fn git_commits(
    root: &Path,
    budget: Duration,
) -> Result<Option<Vec<super::recall::sources::git::Commit>>> {
    if !root.join(".git").exists() {
        return Ok(Some(Vec::new()));
    }
    // a zero budget is already spent: no race with a fast git
    if budget.is_zero() {
        return Ok(None);
    }
    let invalid = |e| MemoryError::Invalid(format!("cannot read git history: {e}"));
    let mut child = Command::new("git")
        .args([
            "--no-pager",
            "log",
            "--all",
            "--no-ext-diff",
            "--no-textconv",
            super::recall::sources::git::HISTORY_FORMAT,
            "--name-only",
            "-z",
        ])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(invalid)?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(MemoryError::Invalid(
            "git history has no output pipe".into(),
        ));
    };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let reader = std::thread::spawn(move || {
        let mut bytes = String::new();
        let result = stdout.read_to_string(&mut bytes).map(|_| bytes);
        let _ = send.send(result);
    });
    let output = receive.recv_timeout(budget);
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(invalid)?;
    let _ = reader.join();
    let Ok(output) = output else {
        return Ok(None);
    };
    let output = output.map_err(invalid)?;
    if !status.success() {
        return Err(MemoryError::Invalid(format!(
            "git history exited with {status}"
        )));
    }
    Ok(Some(super::recall::sources::git::parse_history(&output)))
}

/// Time the start-up note has, checks and send together.
const NOTE_BUDGET: Duration = Duration::from_secs(2);

/// Session start: runs the checks in the background with a 2 s budget and sends one `memory` status note when any count is non-zero. The task ends with the database released; the caller joins it at session end.
pub fn start_note(db: Arc<Db>, root: PathBuf, events: Sender<Event>) -> tokio::task::JoinHandle<()> {
    // Taken before the spawn: rows the first turn writes are not counted.
    let cutoff = teff_store::now_ms();
    tokio::spawn(async move {
        let begun = std::time::Instant::now();
        // The blocking check is awaited to its end (git has its own budget), so `db` is released before this task ends.
        let Ok(Ok(report)) = tokio::task::spawn_blocking(move || run_checks_until(&db, &root, GIT_BUDGET, Some(cutoff))).await else {
            return;
        };
        let gaps = report.gaps();
        let Some(left) = NOTE_BUDGET.checked_sub(begun.elapsed()).filter(|_| gaps > 0) else {
            return;
        };
        let note = Event::StatusNote {
            key: "memory".into(),
            text: format!("memory: {gaps} gaps (teff memory check)"),
        };
        let _ = tokio::time::timeout(left, events.send(note)).await;
    })
}
