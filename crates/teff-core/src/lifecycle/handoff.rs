use super::LifecycleError;
use crate::commands::Handoff;
use crate::context::{date_utc, rfc3339};
use crate::engine::{CommandCx, Shared};
use crate::protocol::{ActivityPhase, Event, Role, SessionId};
use crate::trouble;
use crate::utility::{self, Recorder, UtilityError};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use teff_store::{Db, rows};
use tokio::sync::mpsc::Sender;

const NEXT_HINT: &str = "set the utility role to generate this";
const HELPER_WAIT: Duration = Duration::from_secs(60);
const STEPS: [&str; 3] = ["1 of 3, reading this session", "2 of 3, writing the summary", "3 of 3, saving the file"];
const NOT_HANDED_YET: &str = "Nothing to hand over yet.";

struct GateRow {
    task: Option<String>,
    phase: String,
    verdict: String,
    missing: Value,
    evidence: Value,
    outcome: Option<String>,
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}
fn line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn string(value: &Value) -> String {
    value
        .as_str()
        .map(line)
        .unwrap_or_else(|| value.to_string())
}

pub fn render(db: &Db, session: &SessionId, root: &Path) -> Result<String, LifecycleError> {
    db.flush()?;
    Ok(db.read(|c| {
        let written = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
        let session_row = rows::session(c, &session.0)?;
        let date = UNIX_EPOCH + Duration::from_millis(session_row.as_ref().map_or(0, |s| s.updated_at.max(0) as u64));
        let last_turn: u32 = c.query_row("SELECT COALESCE(MAX(turn),0) FROM (SELECT turn FROM messages WHERE session_id=?1 UNION ALL SELECT turn FROM turn_facts WHERE session_id=?1 UNION ALL SELECT turn FROM turn_summaries WHERE session_id=?1 UNION ALL SELECT turn FROM tool_calls WHERE session_id=?1 UNION ALL SELECT turn FROM prompts WHERE session_id=?1)", [&session.0], |r| r.get(0))?;
        let mut text = format!("# Handoff {}\nWritten: {written}\nSource session: {}; last turn: {last_turn}\n\n## Goal\n", date_utc(date), line(&session.0));
        let decisions = rows::decisions(c, &session.0)?;
        let start = decisions.len().saturating_sub(3);
        for decision in &decisions[start..] {
            text.push_str(&format!("- {}: {}\n", line(decision.input.lines().next().unwrap_or("")), line(decision.understanding.as_deref().unwrap_or(""))));
        }
        if decisions.is_empty() { text.push_str("- No decisions recorded.\n"); }
        let mut query = c.prepare("SELECT task_id,phase,verdict,missing,evidence,outcome FROM gate_decisions WHERE session_id=?1 ORDER BY turn,created_at,rowid")?;
        let gates = query.query_map([&session.0], |r| {
            Ok(GateRow { task: r.get(0)?, phase: r.get(1)?, verdict: r.get(2)?, missing: json(&r.get::<_, String>(3)?), evidence: json(&r.get::<_, Option<String>>(4)?.unwrap_or_default()), outcome: r.get(5)? })
        })?.collect::<Result<Vec<_>, _>>()?;
        let mut routed = BTreeMap::<String, (String, Option<String>)>::new();
        let mut query = c.prepare("SELECT task_id,role,outcome FROM routing_outcomes WHERE session_id=?1 ORDER BY created_at DESC,rowid DESC")?;
        for row in query.query_map([&session.0], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))? {
            let (task, role, outcome) = row?;
            routed.entry(task).or_insert((role, outcome));
        }
        text.push_str(&format!("\n## State\nProject: {}\n", root.display()));
        if let Some(plan) = gates.iter().rev().find_map(|g| g.evidence.pointer("/plan/tasks").and_then(Value::as_array)) {
            for task in plan {
                let id = task["id"].as_str().unwrap_or("");
                let result = gates.iter().rev().find(|g| g.task.as_deref() == Some(id) || g.evidence.pointer("/plan/tasks").and_then(Value::as_array).is_some_and(|tasks| tasks.iter().any(|t| t["id"] == id)));
                let route = routed.get(id);
                let outcome = route.and_then(|r| r.1.as_deref()).or_else(|| result.and_then(|g| g.outcome.as_deref()));
                text.push_str(&format!("- {}: {}; role: {}; outcome: {}\n", line(id), line(task["title"].as_str().unwrap_or("")), route.map_or("not recorded", |r| r.0.as_str()), outcome.unwrap_or("pending")));
            }
        } else { text.push_str("- No plan tasks recorded.\n"); }
        if let Some(last) = gates.last() {
            text.push_str(&format!("Last gate: {} {}; missing: {}\n", last.phase, last.verdict, last.missing));
        } else { text.push_str("Last gate: none.\n"); }
        let mut facts = c.prepare("SELECT call_id,paths,detail,exit_code,error,tool FROM turn_facts WHERE session_id=?1 ORDER BY turn,seq")?;
        let facts = facts.query_map([&session.0], |r| Ok((r.get::<_, Option<String>>(0)?, json(&r.get::<_, String>(1)?), json(&r.get::<_, Option<String>>(2)?.unwrap_or_default()), r.get::<_, Option<i32>>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, Option<String>>(5)?)))?.collect::<Result<Vec<_>, _>>()?;
        let mut changed = BTreeMap::<String, BTreeSet<String>>::new();
        for (index, (call, paths, detail, ..)) in facts.iter().enumerate() {
            let touched = detail.get("touched").or_else(|| detail.get("gate_touched").map(|_| paths));
            for path in touched.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                changed.entry(path.to_string()).or_default().insert(call.clone().unwrap_or_else(|| format!("fact-{index}")));
            }
        }
        text.push_str("\n## Changed files\n");
        if changed.is_empty() { text.push_str("- None recorded.\n"); }
        for (path, calls) in changed { text.push_str(&format!("- {}: {} change(s)\n", line(&path), calls.len())); }
        let mut open = BTreeSet::new();
        let mut latest = BTreeMap::new();
        let mut checks = BTreeMap::new();
        let mut memories = BTreeSet::new();
        for gate in &gates {
            latest.insert((gate.task.as_deref(), gate.phase.as_str()), gate);
            check_runs(&gate.evidence, &mut checks);
            if let Some(tasks) = gate.evidence.get("memories").and_then(Value::as_object) {
                for memory in tasks.values().filter_map(Value::as_array).flatten() {
                    if let Some(id) = memory["id"].as_str() { memories.insert(id.to_string()); }
                }
            }
        }
        for gate in latest.values() {
            for missing in gate.missing.as_array().into_iter().flatten() { open.insert(format!("missing: {}", string(missing))); }
        }
        for (command, (ok, error)) in checks {
            if !ok { open.insert(format!("failed check: {}: {}", line(&command), line(&error))); }
        }
        let mut summaries = c.prepare("SELECT turn,status,summary FROM turn_summaries WHERE session_id=?1 AND status IN ('FAILURE','PARTIAL') ORDER BY turn")?;
        for row in summaries.query_map([&session.0], |r| Ok((r.get::<_, u32>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?)))? {
            let (turn, status, summary) = row?;
            open.insert(format!("turn {turn} {status}: {}", line(&summary)));
        }
        text.push_str("\n## Open items\n");
        if open.is_empty() { text.push_str("- None recorded.\n"); }
        for item in open { text.push_str(&format!("- {item}\n")); }
        text.push_str(&format!("\n## Next\n{NEXT_HINT}\n\n## Memory\n"));
        if memories.is_empty() { text.push_str("- None retrieved.\n"); }
        for id in memories { text.push_str(&format!("- {}\n", line(&id))); }
        Ok(text)
    })?)
}

// [SOT:handoff:fresh] Append work since the render stamp and current state before the full-document probe.
pub fn append_fresh(
    shared: &Shared,
    session: &SessionId,
    text: &str,
) -> Result<String, LifecycleError> {
    let since = text
        .lines()
        .nth(1)
        .and_then(|s| s.strip_prefix("Written: "))
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map_or(i64::MAX, |stamp| stamp.timestamp_millis());
    let budget = super::budget::state(&shared.db, session, &shared.settings)?;
    let (delta, running, blocking) = shared.db.read(|c| {
        let mut sql = String::from("SELECT at,kind,id,body FROM (
            SELECT MIN(created_at) AS at,'Turn' AS kind,CAST(turn AS TEXT) AS id,'' AS body FROM (
              SELECT turn,created_at FROM messages WHERE session_id=?1
              UNION ALL SELECT turn,created_at FROM turn_facts WHERE session_id=?1
              UNION ALL SELECT turn,created_at FROM turn_summaries WHERE session_id=?1)
              WHERE created_at>?2 GROUP BY turn
            UNION ALL SELECT created_at,'Tool call',id,tool || ' (' || status || ')' FROM tool_calls WHERE session_id=?1 AND created_at>?2
            UNION ALL SELECT created_at,'Files changed',id,COALESCE(detail,'{}') || char(9) || paths FROM turn_facts WHERE session_id=?1 AND created_at>?2
              AND (json_array_length(detail,'$.touched')>0 OR (json_type(detail,'$.touched') IS NULL AND json_type(detail,'$.gate_touched') IS NOT NULL AND json_array_length(paths)>0))
            UNION ALL SELECT created_ms,'Blocking message',CAST(id AS TEXT),subject FROM agent_messages WHERE session_id=?1 AND created_ms>?2 AND blocking=1 AND status='open'
            UNION ALL SELECT ended_at,'Subagent result',agent_id,COALESCE(ret,'') FROM subagent_runs WHERE parent_session=?1 AND ended_at>?2");
        let commits: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='commits')", [], |r| r.get(0))?;
        if commits {
            sql.push_str(" UNION ALL SELECT at,'Commit',sha,subject FROM commits WHERE session_id=?1 AND at>?2");
        }
        sql.push_str(") ORDER BY at,kind,id LIMIT 40");
        let mut query = c.prepare(&sql)?;
        let mut delta = Vec::new();
        for row in query.query_map(rusqlite::params![session.0, since], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))? {
            let (kind, id, body) = row?;
            let body = if kind == "Files changed" {
                let (detail, paths) = body.split_once('\t').unwrap_or(("{}", "[]"));
                let detail = json(detail);
                let paths = json(paths);
                let touched = detail.get("touched").unwrap_or(&paths);
                let paths = touched.as_array().into_iter().flatten().filter_map(Value::as_str).map(line).collect::<Vec<_>>();
                if paths.is_empty() { continue; }
                paths.join(", ")
            } else { line(&body) };
            delta.push(format!("- {kind} {}: {body}\n", line(&id)));
        }
        let mut query = c.prepare("SELECT agent_id,role FROM subagent_runs WHERE parent_session=?1 AND started_at IS NOT NULL AND ended_at IS NULL ORDER BY agent_id")?;
        let running = query.query_map([&session.0], |r| Ok(format!("- {} ({})\n", line(&r.get::<_, String>(0)?), line(&r.get::<_, String>(1)?))))?.collect::<Result<Vec<_>, _>>()?;
        let mut query = c.prepare("SELECT id,subject FROM agent_messages WHERE session_id=?1 AND blocking=1 AND status='open' ORDER BY created_ms,id")?;
        let blocking = query.query_map([&session.0], |r| Ok(format!("- {}: {}\n", r.get::<_, i64>(0)?, line(&r.get::<_, String>(1)?))))?.collect::<Result<Vec<_>, _>>()?;
        Ok((delta, running, blocking))
    })?;
    let mut text = format!("{text}\n## Since written\n");
    if delta.is_empty() {
        text.push_str("none\n");
    }
    for entry in delta {
        text.push_str(&entry);
    }
    let limit = budget
        .limit_usd
        .map_or_else(|| "unlimited".to_string(), |usd| format!("${usd:.2}"));
    text.push_str(&format!("\n## Live state\nMode: {}\nBudget: ${:.2} spent; limit: {limit}; unpriced calls: {}\nRole models:\n", shared.mode().as_str(), budget.spent_usd, budget.unpriced_calls));
    for (name, role) in [
        ("orchestrator", Role::Orchestrator),
        ("implementor", Role::Implementor),
        ("worker", Role::Worker),
        ("reviewer", Role::Reviewer),
        ("utility", Role::Utility),
    ] {
        let model = shared
            .models
            .current(role)
            .map_or_else(|| "none".to_string(), |key| line(&key.to_string()));
        text.push_str(&format!("- {name}: {model}\n"));
    }
    text.push_str("Harness controls off: none\nRunning subagents:\n");
    if running.is_empty() {
        text.push_str("none\n");
    }
    for entry in running {
        text.push_str(&entry);
    }
    text.push_str("Open blocking messages:\n");
    if blocking.is_empty() {
        text.push_str("none\n");
    }
    for entry in blocking {
        text.push_str(&entry);
    }
    Ok(text)
}

fn check_runs(value: &Value, checks: &mut BTreeMap<String, (bool, String)>) {
    match value {
        Value::Object(fields) => {
            if let (Some(command), Some(ok)) = (value["command"].as_str(), value["ok"].as_bool()) {
                checks.insert(
                    command.to_string(),
                    (
                        ok,
                        value["first_error"]
                            .as_str()
                            .or_else(|| value["tail"].as_str())
                            .unwrap_or("")
                            .to_string(),
                    ),
                );
            }
            for value in fields.values() {
                check_runs(value, checks);
            }
        }
        Value::Array(items) => {
            for value in items {
                check_runs(value, checks);
            }
        }
        _ => {}
    }
}

pub(crate) fn plan_titles(db: &Db, session: &SessionId) -> Result<Vec<String>, LifecycleError> {
    db.flush()?;
    Ok(db.read(|c| {
        let mut query = c.prepare("SELECT evidence FROM gate_decisions WHERE session_id=?1 AND phase='plan' ORDER BY turn DESC,created_at DESC,rowid DESC LIMIT 1")?;
        let mut rows = query.query([&session.0])?;
        let evidence = rows.next()?.map(|r| r.get::<_, Option<String>>(0)).transpose()?.flatten().unwrap_or_default();
        Ok(json(&evidence).pointer("/plan/tasks").and_then(Value::as_array).into_iter().flatten().filter_map(|t| t["title"].as_str().map(str::to_string)).collect())
    })?)
}

pub async fn write_handoff(
    shared: &Shared,
    session: &SessionId,
    note: Option<&str>,
) -> Result<PathBuf, LifecycleError> {
    write_handoff_steps(shared, session, note, None).await.map(|written| written.path)
}

/// What a handoff wrote, and why its summary paragraph is missing when it is.
pub struct Written {
    pub path: PathBuf,
    pub without: Option<String>,
}

async fn step(steps: Option<&Sender<Event>>, n: usize) {
    if let Some(events) = steps {
        let detail = Some(STEPS[n].to_string());
        let _ = events.send(Event::Activity { phase: ActivityPhase::HandingOff, detail }).await;
    }
}

// [SOT:session:handoff-steps] Three steps are sent while the document is written; the helper model has 60 seconds.
pub async fn write_handoff_steps(
    shared: &Shared,
    session: &SessionId,
    note: Option<&str>,
    steps: Option<&Sender<Event>>,
) -> Result<Written, LifecycleError> {
    step(steps, 0).await;
    let mut text = render(&shared.db, session, &shared.root)?;
    step(steps, 1).await;
    let prompt = text.split("\n## Next\n").next().unwrap_or(&text);
    let asked = utility::complete(shared.models.as_ref(), Role::Utility, "Write one paragraph, at most 120 words, naming the next actions from this session handoff.", prompt, 200, Some(Recorder { db: &shared.db, session, turn: 0 }));
    let mut without = None;
    let next = match tokio::time::timeout(HELPER_WAIT, asked).await {
        Ok(Ok(next)) => next.split_whitespace().take(120).collect::<Vec<_>>().join(" "),
        Ok(Err(UtilityError::NoModel { .. })) => NEXT_HINT.to_string(),
        Ok(Err(error)) => {
            without = Some(format!("the helper model failed: {error}"));
            format!("{NEXT_HINT} (generation failed: {error})")
        }
        Err(_) => {
            without = Some("the helper model did not answer in 60 seconds".to_string());
            format!("{NEXT_HINT} (the helper model did not answer in 60 seconds)")
        }
    };
    text = text.replacen(NEXT_HINT, &next, 1);
    if let Some(note) = note {
        let at = text.find("\n## Memory\n").expect("rendered memory section");
        text.insert_str(at, &format!("\n## Note from the user\n{note}\n"));
    }
    step(steps, 2).await;
    let folder = shared.folder.join("handoffs");
    std::fs::create_dir_all(&folder)?;
    let stamp = rfc3339(SystemTime::now());
    let stamp = format!("{}-{}{}", &stamp[..10], &stamp[11..13], &stamp[14..16]);
    let slug: String = session
        .0
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(32)
        .collect();
    let slug = if slug.is_empty() { "session" } else { &slug };
    for suffix in 0u32.. {
        let suffix = if suffix == 0 {
            String::new()
        } else {
            format!("-{suffix}")
        };
        let path = folder.join(format!("{stamp}-{slug}{suffix}.md"));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        return Ok(Written { path, without });
    }
    Err(LifecycleError::Invalid(
        "handoff filename space exhausted".into(),
    ))
}

pub struct HandoffWriter;

impl HandoffWriter {
    /// The path as the user reads it: relative to the project inside it, `~` for the home folder.
    pub fn shown(path: &Path, root: &Path) -> String {
        if let Some(inside) = Self::below(path, root) {
            return inside.display().to_string();
        }
        if let Some(home) = std::env::home_dir()
            && let Some(inside) = Self::below(path, &home)
        {
            return format!("~{}{}", std::path::MAIN_SEPARATOR, inside.display());
        }
        path.display().to_string()
    }

    /// `path` below `folder`, as given or else with the links of both resolved.
    fn below(path: &Path, folder: &Path) -> Option<PathBuf> {
        if let Ok(inside) = path.strip_prefix(folder) {
            return Some(inside.to_path_buf());
        }
        let folder = std::fs::canonicalize(folder).ok()?;
        let resolved = match std::fs::canonicalize(path) {
            Ok(resolved) => resolved,
            // A file not written yet: resolve its folder and keep its name.
            Err(_) => std::fs::canonicalize(path.parent()?).ok()?.join(path.file_name()?),
        };
        resolved.strip_prefix(&folder).ok().map(Path::to_path_buf)
    }

    /// The result of a handoff that wrote its file; `without` says why the paragraph is missing.
    pub fn written(path: &Path, root: &Path, without: Option<&str>) -> String {
        let shown = Self::shown(path, root);
        let why = match without {
            Some(reason) => format!("{shown} (without the summary paragraph: {reason})"),
            None => shown,
        };
        trouble::build("The notes for the next session are written", &why, "/new, then ask teff to read this file")
    }

    pub fn failed(why: &str) -> String {
        if why == NOT_HANDED_YET {
            return why.to_string();
        }
        if let Some(sentence) = Self::store_sentence(why) {
            return trouble::build(
                "The session could not be saved",
                sentence,
                "/handoff keeps your work; then start again",
            );
        }
        trouble::build("The handoff was not written", why, "/handoff to try again")
    }

    fn store_sentence(why: &str) -> Option<&str> {
        let rest = why.strip_prefix("teff-store: ").unwrap_or(why);
        if let Some(sentence) = rest.strip_prefix("sqlite: ") {
            return Some(sentence);
        }
        (rest != why).then_some(rest)
    }

    fn has_assistant(shared: &Shared, session: &SessionId) -> Result<bool, LifecycleError> {
        shared.db.flush()?;
        Ok(shared.db.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = ?1 AND role = 'assistant')",
                [&session.0],
                |r| r.get::<_, i64>(0),
            )? != 0)
        })?)
    }

    fn log_store_error(shared: &Shared, session: &SessionId, error: &LifecycleError) {
        if !matches!(error, LifecycleError::Store(_)) {
            return;
        }
        let row = rows::ErrorRow {
            id: teff_store::new_id(),
            session_id: Some(session.0.clone()),
            kind: "store".into(),
            code: Some("handoff".into()),
            message: format!("the session could not be saved: {error}"),
            context: None,
            created_at: teff_store::now_ms(),
        };
        shared.db.submit(move |tx| rows::insert_error(tx, &row));
    }

    /// The document of a handoff to a new orchestrator, with its steps sent on `events`.
    pub async fn document(shared: &Shared, session: &SessionId, note: Option<&str>, events: &Sender<Event>) -> Result<PathBuf, String> {
        match Self::has_assistant(shared, session) {
            Ok(true) => {}
            Ok(false) => return Err(NOT_HANDED_YET.to_string()),
            Err(error) => {
                Self::log_store_error(shared, session, &error);
                return Err(Self::failed(&error.to_string()));
            }
        }
        write_handoff_steps(shared, session, note, Some(events))
            .await
            .map(|done| done.path)
            .map_err(|error| {
                Self::log_store_error(shared, session, &error);
                if matches!(&error, LifecycleError::Store(_)) {
                    Self::failed(&error.to_string())
                } else {
                    error.to_string()
                }
            })
    }

    /// The whole handoff with its steps sent on `events`: the finding to show, or the error to show.
    pub async fn run(shared: &Shared, session: &SessionId, note: Option<&str>, events: &Sender<Event>) -> Result<String, String> {
        match Self::has_assistant(shared, session) {
            Ok(true) => {}
            Ok(false) => return Ok(NOT_HANDED_YET.to_string()),
            Err(error) => {
                Self::log_store_error(shared, session, &error);
                return Err(Self::failed(&error.to_string()));
            }
        }
        match write_handoff_steps(shared, session, note, Some(events)).await {
            Ok(done) => Ok(Self::written(&done.path, &shared.root, done.without.as_deref())),
            Err(error) => {
                Self::log_store_error(shared, session, &error);
                Err(Self::failed(&error.to_string()))
            }
        }
    }
}

impl Handoff for HandoffWriter {
    fn beside_the_loop(&self) -> bool {
        true
    }

    fn write<'a>(&'a self, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, Result<PathBuf, String>> {
        Box::pin(async move {
            let (shared, session) = (cx.shared().clone(), cx.session().clone());
            match Self::has_assistant(&shared, &session) {
                Ok(true) => {}
                Ok(false) => return Err(NOT_HANDED_YET.to_string()),
                Err(error) => {
                    Self::log_store_error(&shared, &session, &error);
                    return Err(error.to_string());
                }
            }
            write_handoff(&shared, &session, None)
                .await
                .map_err(|error| {
                    Self::log_store_error(&shared, &session, &error);
                    error.to_string()
                })
        })
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn a_path_through_a_link_is_shown_relative_to_the_project() {
        use super::HandoffWriter;

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        let resolved = std::fs::canonicalize(&folder).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&resolved, &link).unwrap();
        std::fs::write(resolved.join("notes.md"), "notes").unwrap();

        for name in ["notes.md", "not-written-yet.md"] {
            assert_eq!(HandoffWriter::shown(&link.join(name), &resolved), name);
            assert_eq!(HandoffWriter::shown(&resolved.join(name), &link), name);
        }
    }
}
