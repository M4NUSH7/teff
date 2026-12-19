use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, types::ValueRef};
use serde::Serialize;
use serde_json::{Map, Value};
use teff_store::Db;

use crate::judge_context::{drop_outside_root, redact_secrets};
use crate::protocol::{AgentId, SessionId};
use crate::subagents::display::{Known, display_id, initial_of, resolve};
use crate::subagents::label_of;
use super::state::{TurnState, prefix_changes};

#[derive(Debug, thiserror::Error)]
pub enum TraceError {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Trace {
    pub session: SessionHead,
    pub summary: Summary,
    pub timeline: Vec<Entry>,
    pub notes: Vec<String>,
    /// Every agent of the traced tree, for `--agent`; not part of the document.
    #[serde(skip)]
    pub agents: Vec<AgentRef>,
}

/// One agent of the traced tree: its internal label, display id and session.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRef {
    pub label: String,
    pub display: String,
    pub session: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SessionHead {
    pub id: String,
    pub project: String,
    pub role: String,
    pub model: Option<String>,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub turns: u32,
    pub children: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    pub at_ms: i64,
    pub turn: Option<u32>,
    pub session: String,
    pub kind: EntryKind,
    pub text: String,
    /// `worker-1 W-A12F`: the agent whose session this is, when it is one.
    pub agent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum EntryKind {
    Prompt, State, Model, Tool, Permission, Gate, Judge, Message, Deviation,
    Override, Subagent, UserShell, Loop, Error,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub tokens: Vec<PhaseTokens>,
    pub tools: Vec<ToolOutcome>,
    pub permissions: PermissionCounts,
    pub gate: Vec<GateCount>,
    pub judge: JudgeSummary,
    pub loops: Vec<LoopFinding>,
    pub deviations: DeviationCounts,
    pub overrides: Vec<OverrideCount>,
    pub prefix_changes: u32,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PhaseTokens {
    pub phase: String,
    pub calls: u64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub reasoning: i64,
    pub cost_usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ToolOutcome {
    pub tool: String,
    pub ok: u64,
    pub failed: u64,
    pub denied: u64,
    pub cancelled: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PermissionCounts {
    pub asked: u64,
    pub allowed_once: u64,
    pub allowed_always: u64,
    pub denied: u64,
    pub by_rule: u64,
    pub by_mode: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct GateCount {
    pub phase: String,
    pub behaviour: String,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct JudgeSummary {
    pub total: u64,
    pub unknown: u64,
    pub by_use: Vec<JudgeUse>,
    pub by_tier: Vec<JudgeTier>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct JudgeUse {
    pub name: String,
    pub total: u64,
    pub unknown: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct JudgeTier {
    pub tier: String,
    pub total: u64,
    pub unknown: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LoopFinding {
    pub kind: String,
    pub tool: String,
    pub count: u64,
    pub first_turn: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DeviationCounts {
    pub total: u64,
    pub allowed: u64,
    pub denied: u64,
    pub escalated: u64,
    pub defaulted: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct OverrideCount {
    pub outcome: String,
    pub count: u64,
}

pub fn open_readonly(path: &Path) -> Result<Connection, TraceError> {
    Ok(Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

pub fn resolve_session(db: &Db, arg: Option<&str>) -> Result<SessionId, TraceError> {
    resolve_connection(&open_readonly(db.path())?, arg)
}

pub fn resolve_connection(c: &Connection, arg: Option<&str>) -> Result<SessionId, TraceError> {
    if arg.is_none() || arg == Some("latest") {
        return c.query_row(
            "SELECT id FROM sessions WHERE parent_id IS NULL ORDER BY created_at DESC, id DESC LIMIT 1",
            [], |r| r.get::<_, String>(0),
        ).optional()?.map(SessionId).ok_or_else(|| TraceError::Invalid("no recorded sessions".into()));
    }
    let arg = arg.unwrap_or_default();
    if let Some(id) = c.query_row("SELECT id FROM sessions WHERE id = ?1", [arg], |r| r.get(0)).optional()? {
        return Ok(SessionId(id));
    }
    let mut stmt = c.prepare("SELECT id FROM sessions WHERE substr(id, 1, length(?1)) = ?1 ORDER BY id LIMIT 5")?;
    let ids = stmt.query_map([arg], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    if arg.chars().count() >= 4 && ids.len() == 1 {
        return Ok(SessionId(ids[0].clone()));
    }
    let reason = if arg.chars().count() < 4 { "prefix needs at least 4 characters" }
        else if ids.is_empty() { "unknown session" } else { "ambiguous session" };
    Err(TraceError::Invalid(format!("{reason}: {arg}; candidates: {}", if ids.is_empty() { "none".into() } else { ids.join(", ") })))
}

/// The text `teff trace --commit <sha>` prints, or `not made by teff` for any other commit.
pub fn commit_lineage(c: &Connection, sha: &str) -> Result<String, TraceError> {
    const OUTSIDE: &str = "not made by teff";
    let table: Option<String> = c
        .query_row("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'commits'", [], |r| r.get(0))
        .optional()?;
    if table.is_none() || sha.chars().count() < 4 {
        return Ok(OUTSIDE.into());
    }
    let mut stmt = c.prepare(
        "SELECT sha, subject, branch, session_id, turn, run_id, decision_id, made_by_teff
         FROM commits WHERE substr(sha, 1, length(?1)) = ?1 ORDER BY sha LIMIT 2",
    )?;
    let found = stmt
        .query_map([sha], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let [(full, subject, branch, session, turn, run, decision, made)] = found.as_slice() else {
        return if found.is_empty() { Ok(OUTSIDE.into()) } else { Err(TraceError::Invalid(format!("ambiguous commit: {sha}"))) };
    };
    if *made == 0 {
        return Ok(OUTSIDE.into());
    }
    let none = || "none".to_string();
    // A commit made in a subagent's session names that agent, its task and the orchestrator above it.
    let owner: Option<(String, String, Option<String>)> = match session {
        Some(session) => c
            .query_row(
                "SELECT agent_id, parent_session, task_id FROM subagent_runs WHERE session_id = ?1 LIMIT 1",
                [session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        None => None,
    };
    let (agent, orchestrator, task) = match owner {
        Some((agent, parent, task)) => (agent, Some(parent), task),
        None => ("orchestrator".to_string(), session.clone(), None),
    };
    Ok([
        format!("commit {full}"),
        format!("subject: {subject}"),
        format!("branch: {}", branch.clone().unwrap_or_else(none)),
        format!("turn: {}", turn.map_or_else(none, |t| t.to_string())),
        format!("run: {}", run.clone().or(task).unwrap_or_else(none)),
        format!("agent: {agent}"),
        format!("session: {}", orchestrator.unwrap_or_else(none)),
        format!("decision: {}", decision.clone().unwrap_or_else(none)),
    ]
    .join("
")
        + "
")
}

type Row = Map<String, Value>;

fn s<'a>(r: &'a Row, key: &str) -> &'a str {
    r.get(key).and_then(Value::as_str).unwrap_or("")
}

fn n(r: &Row, key: &str) -> i64 {
    r.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn optional(r: &Row, key: &str) -> Option<String> {
    r.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn sanitize(text: &str, root: &Path) -> String {
    drop_outside_root(&redact_secrets(text, &[]), root).replace("<outside>", "<outside project>")
}

fn cut(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() { result.push_str("..."); }
    result
}

fn rows(c: &Connection, table: &str, session: &str, notes: &mut Vec<String>) -> Result<Vec<Row>, TraceError> {
    let exists = c.query_row("SELECT 1 FROM sqlite_master WHERE name = ?1", [table], |_| Ok(())).optional()?.is_some();
    if !exists {
        notes.push(format!("no {table} in this database"));
        return Ok(Vec::new());
    }
    let key = if table == "sessions" { "id" } else { "session_id" };
    let query = format!(
        "WITH RECURSIVE family(id,parent_id,handoff_from) AS (
           SELECT id,parent_id,handoff_from FROM sessions WHERE id=?1 UNION
           SELECT s.id,s.parent_id,s.handoff_from FROM sessions s JOIN family f
             ON s.parent_id=f.id OR s.handoff_from=f.id)
         SELECT t.* FROM {table} t JOIN family f ON t.{key}=f.id ORDER BY t.rowid"
    );
    let mut stmt = c.prepare(&query)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_string).collect();
    Ok(stmt.query_map([session], |r| {
        let mut result = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match r.get_ref(i)? {
                ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                ValueRef::Integer(v) => Value::from(v),
                ValueRef::Real(v) => Value::from(v),
                ValueRef::Text(v) => Value::String(String::from_utf8_lossy(v).into_owned()),
            };
            result.insert(name.clone(), value);
        }
        Ok(result)
    })?.collect::<Result<Vec<_>, _>>()?)
}

fn entry(t: &mut Trace, r: &Row, kind: EntryKind, text: String, root: &Path) {
    let at_ms = r.get("created_at").or_else(|| r.get("created_ms")).or_else(|| r.get("started_at")).and_then(Value::as_i64).unwrap_or(0);
    t.timeline.push(Entry {
        at_ms,
        turn: r.get("turn").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()),
        session: sanitize(s(r, "session_id"), root),
        kind,
        text: sanitize(&text, root),
        agent: None,
    });
}

fn state(r: &Row) -> TurnState {
    TurnState {
        session: SessionId(s(r, "session_id").into()), turn: n(r, "turn") as u32,
        created_ms: n(r, "created_ms"), role: s(r, "role").into(), mode: s(r, "mode").into(),
        model: optional(r, "model"), effort: optional(r, "effort"), output_style: s(r, "output_style").into(),
        plan_enforce: n(r, "plan_enforce") != 0, git_push: optional(r, "git_push"), branch: optional(r, "branch"),
        context_used: r.get("context_used").and_then(Value::as_f64), prefix_sha: s(r, "prefix_sha").into(),
        tools_sha: s(r, "tools_sha").into(), prefix_tokens: n(r, "prefix_tokens") as u32, settings_sha: s(r, "settings_sha").into(),
        harness: serde_json::from_str(s(r, "harness")).unwrap_or_else(|_| serde_json::json!({})),
    }
}

pub fn use_name(number: i64) -> String {
    match number {
        1 => "NeedsPlan", 2 => "Coverage", 3 => "Scope", 4 => "Contradiction", 5 => "Difficulty",
        7 => "Skill", 8 => "MemoryRelevant", 9 => "Requirement", 10 => "GitKind", 11 => "ShellRisk",
        12 => "ReturnValid", 13 => "MemoryCompile", 14 => "Narration", 15 => "StaleResult",
        16 => "SotKeyword", 17 => "OverrideIntent", 20 => "Deviation", 21 => "StepDone", 22 => "Decide",
        _ => return format!("use {number}"),
    }.into()
}

/// The agents of the tree: each subagent run, and each session with no parent as `orchestrator`.
fn agents_of(sessions: &[Row], runs: &[Row], root: &Path) -> Vec<AgentRef> {
    let peers: Vec<SessionId> = sessions.iter().map(|r| SessionId(s(r, "id").into())).collect();
    sessions
        .iter()
        .filter_map(|r| {
            let id = s(r, "id");
            let label = runs.iter().find(|run| s(run, "session_id") == id).map(|run| s(run, "agent_id").to_owned())
                .or_else(|| s(r, "parent_id").is_empty().then(|| "orchestrator".to_owned()))?;
            let initial = initial_of(label_of(&AgentId(label.clone())));
            Some(AgentRef {
                display: display_id(initial, &SessionId(id.into()), &peers),
                label: sanitize(&label, root),
                session: sanitize(id, root),
            })
        })
        .collect()
}

/// Keeps the timeline of one agent, named by its internal label or a display id.
pub fn only_agent(t: &mut Trace, input: &str) -> Result<(), TraceError> {
    let known: Vec<Known> = t
        .agents
        .iter()
        .map(|a| Known { agent: AgentId(a.label.clone()), session: SessionId(a.session.clone()) })
        .collect();
    let found = resolve(input, &known).map_err(|e| TraceError::Invalid(e.to_string()))?;
    let shown = t.agents.iter().find(|a| a.session == found.session.0).map(|a| format!("{} {}", a.label, a.display)).unwrap_or_default();
    t.timeline.retain(|e| e.session == found.session.0);
    t.notes.push(format!("timeline limited to {shown}"));
    Ok(())
}

// [SOT:trace:collect] Read a session and its descendants without migrating or writing their database.
pub fn collect(db: &Db, session: &SessionId, root: &Path) -> Result<Trace, TraceError> {
    collect_connection(&open_readonly(db.path())?, session, root)
}

pub fn collect_connection(c: &Connection, session: &SessionId, root: &Path) -> Result<Trace, TraceError> {
    let mut t = Trace::default();
    let sessions = rows(c, "sessions", &session.0, &mut t.notes)?;
    let head = sessions.iter().find(|r| s(r, "id") == session.0).ok_or_else(|| TraceError::Invalid("unknown session".into()))?;
    t.session = SessionHead {
        id: sanitize(s(head, "id"), root), project: sanitize(&root.file_name().unwrap_or_default().to_string_lossy(), root),
        role: sanitize(s(head, "role"), root), model: optional(head, "model").map(|v| sanitize(&v, root)),
        started_ms: n(head, "created_at"), ended_ms: head.get("ended_at").and_then(Value::as_i64),
        turns: 0, children: sessions.len().saturating_sub(1) as u32,
    };
    for r in rows(c, "messages", &session.0, &mut t.notes)? {
        if s(&r, "session_id") == session.0 { t.session.turns = t.session.turns.max(n(&r, "turn") as u32); }
        if s(&r, "role") == "user" {
            entry(&mut t, &r, EntryKind::Prompt, cut(&sanitize(s(&r, "content"), root), 300), root);
        }
    }
    let states = rows(c, "turn_state", &session.0, &mut t.notes)?;
    let mut grouped = BTreeMap::<String, Vec<TurnState>>::new();
    for r in &states { grouped.entry(s(r, "session_id").into()).or_default().push(state(r)); }
    let mut changes = BTreeSet::new();
    for (id, states) in &mut grouped {
        states.sort_by_key(|r| r.turn);
        for change in prefix_changes(states) { changes.insert((id.clone(), change.turn)); }
    }
    t.summary.prefix_changes = changes.len() as u32;
    for r in states {
        let changed = changes.contains(&(s(&r, "session_id").into(), n(&r, "turn") as u32));
        entry(&mut t, &r, EntryKind::State, format!("mode={} model={} effort={} branch={} harness={}{}", s(&r, "mode"), s(&r, "model"), s(&r, "effort"), s(&r, "branch"), state(&r).harness, if changed { " prefix changed" } else { "" }), root);
    }
    // Trace is read-only and never migrates, so a database from an earlier release is read with a note.
    let columns = c.prepare("PRAGMA table_info(usage_log)")?.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<Vec<_>, _>>()?;
    let judged = c.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", ["judge_answers"], |_| Ok(())).optional()?.is_some();
    if !judged || !columns.iter().any(|name| name == "role") {
        t.notes.push("this project database predates this release: roles show as unknown and judge use is missing until any teff command in the project upgrades it".into());
    }
    let mut tokens = BTreeMap::<String, PhaseTokens>::new();
    for r in rows(c, "usage_log", &session.0, &mut t.notes)? {
        let phase = sanitize(optional(&r, "role").as_deref().unwrap_or("unknown"), root);
        let p = tokens.entry(phase.clone()).or_insert_with(|| PhaseTokens { phase, ..PhaseTokens::default() });
        p.calls += 1; p.input += n(&r, "input"); p.output += n(&r, "output");
        p.cache_read += n(&r, "cache_read"); p.cache_write += n(&r, "cache_write"); p.reasoning += n(&r, "reasoning");
        let cost = r.get("cost_usd").and_then(Value::as_f64).unwrap_or(0.0);
        p.cost_usd += cost; t.summary.cost_usd += cost;
        entry(&mut t, &r, EntryKind::Model, format!("{}/{} input={} output={} cache_read={} cache_write={} reasoning={} cost_usd={} cache_miss={} outcome={} retries={}", s(&r, "provider"), optional(&r, "model_served").as_deref().unwrap_or(s(&r, "model_requested")), n(&r, "input"), n(&r, "output"), n(&r, "cache_read"), n(&r, "cache_write"), n(&r, "reasoning"), cost, s(&r, "cache_miss"), s(&r, "outcome"), n(&r, "retries")), root);
    }
    t.summary.tokens = tokens.into_values().collect();
    let mut tools = BTreeMap::<String, ToolOutcome>::new();
    let mut calls = rows(c, "tool_calls", &session.0, &mut t.notes)?;
    calls.sort_by(|a, b| (s(a, "session_id"), n(a, "created_at"), n(a, "turn")).cmp(&(s(b, "session_id"), n(b, "created_at"), n(b, "turn"))));
    for r in &calls {
        let tool = sanitize(s(r, "tool"), root);
        let counts = tools.entry(tool.clone()).or_insert_with(|| ToolOutcome { tool, ..ToolOutcome::default() });
        match s(r, "status") { "ok" => counts.ok += 1, "failed" => counts.failed += 1, "denied" => counts.denied += 1, "cancelled" => counts.cancelled += 1, _ => {} }
        let input: Value = serde_json::from_str(s(r, "input")).unwrap_or(Value::Null);
        let target = ["path", "file", "command", "target", "query"].iter().find_map(|key| input.get(key).and_then(Value::as_str)).unwrap_or(s(r, "input"));
        entry(&mut t, r, EntryKind::Tool, format!("{} {} status={} exit={} duration_ms={}{}", s(r, "tool"), cut(&sanitize(target, root), 200), s(r, "status"), r.get("exit_code").unwrap_or(&Value::Null), r.get("duration_ms").unwrap_or(&Value::Null), optional(r, "blob").map(|b| format!(" blob={b}")).unwrap_or_default()), root);
    }
    t.summary.tools = tools.into_values().collect();
    for r in &calls {
        let p = &mut t.summary.permissions;
        match s(r, "approval") {
            "allow_once" => { p.asked += 1; p.allowed_once += 1; }
            "allow_always" => { p.asked += 1; p.allowed_always += 1; }
            "deny" => { p.asked += 1; p.denied += 1; }
            "rule" => p.by_rule += 1, "mode" => p.by_mode += 1, _ => continue,
        }
        if matches!(s(r, "approval"), "allow_once" | "allow_always" | "deny") {
            entry(&mut t, r, EntryKind::Permission, format!("{} {}", s(r, "tool"), s(r, "approval")), root);
        }
    }
    let mut gates = BTreeMap::<(String, String), u64>::new();
    for r in rows(c, "gate_decisions", &session.0, &mut t.notes)? {
        *gates.entry((sanitize(s(&r, "phase"), root), sanitize(s(&r, "behaviour"), root))).or_default() += 1;
        let missing: Value = serde_json::from_str(s(&r, "missing")).unwrap_or(Value::Null);
        let missing = missing.as_array().map_or(0, Vec::len);
        entry(&mut t, &r, EntryKind::Gate, format!("{} verdict={} weight={} behaviour={} missing={missing}", s(&r, "phase"), s(&r, "verdict"), r.get("weight").unwrap_or(&Value::Null), s(&r, "behaviour")), root);
    }
    t.summary.gate = gates.into_iter().map(|((phase, behaviour), count)| GateCount { phase, behaviour, count }).collect();
    let mut uses = BTreeMap::<String, JudgeUse>::new();
    let mut tiers = BTreeMap::<String, JudgeTier>::new();
    for r in rows(c, "judge_answers", &session.0, &mut t.notes)? {
        let name = use_name(n(&r, "use_no"));
        let tier = sanitize(optional(&r, "judge").as_deref().unwrap_or("none"), root);
        let unknown = u64::from(s(&r, "decoded") == "\"unknown\"");
        t.summary.judge.total += 1; t.summary.judge.unknown += unknown;
        let u = uses.entry(name.clone()).or_insert_with(|| JudgeUse { name: name.clone(), ..JudgeUse::default() });
        u.total += 1; u.unknown += unknown;
        let v = tiers.entry(tier.clone()).or_insert_with(|| JudgeTier { tier: tier.clone(), ..JudgeTier::default() });
        v.total += 1; v.unknown += unknown;
        entry(&mut t, &r, EntryKind::Judge, format!("{name} decoded={} tier={tier} model={} context_sha={} latency_ms={}", s(&r, "decoded"), s(&r, "judge_model"), s(&r, "context_sha").chars().take(12).collect::<String>(), r.get("latency_ms").unwrap_or(&Value::Null)), root);
    }
    t.summary.judge.by_use = uses.into_values().collect(); t.summary.judge.by_tier = tiers.into_values().collect();
    for r in rows(c, "agent_messages", &session.0, &mut t.notes)? {
        entry(&mut t, &r, EntryKind::Message, format!("{} {}: {} from={} to={}", s(&r, "kind"), s(&r, "subject"), s(&r, "body"), s(&r, "from_agent"), s(&r, "to_agent")), root);
        if s(&r, "kind") == "deviation" {
            let d = &mut t.summary.deviations;
            d.total += 1;
            d.allowed += u64::from(s(&r, "decision") == "approve" || (s(&r, "decided_by") == "judge" && matches!(s(&r, "answer"), "allow" | "yes" | "\"yes\"" | "\"allow\"")));
            d.denied += u64::from(s(&r, "decision") == "deny");
            d.escalated += u64::from(matches!(s(&r, "decided_by"), "orchestrator" | "user"));
            d.defaulted += u64::from(n(&r, "default_applied") == 1);
            entry(&mut t, &r, EntryKind::Deviation, format!("{}: {} decision={} decided_by={} default_applied={} answer={}", s(&r, "subject"), s(&r, "body"), s(&r, "decision"), s(&r, "decided_by"), n(&r, "default_applied"), s(&r, "answer")), root);
        }
    }
    let mut overrides = BTreeMap::<String, u64>::new();
    for r in rows(c, "overrides", &session.0, &mut t.notes)? {
        *overrides.entry(sanitize(s(&r, "outcome"), root)).or_default() += 1;
        entry(&mut t, &r, EntryKind::Override, format!("rule={} path={} judge_answer={} outcome={} action={} user_text={}", s(&r, "rule"), s(&r, "path"), s(&r, "judge_answer"), s(&r, "outcome"), s(&r, "action"), s(&r, "user_text")), root);
    }
    t.summary.overrides = overrides.into_iter().map(|(outcome, count)| OverrideCount { outcome, count }).collect();
    let runs = rows(c, "subagent_runs", &session.0, &mut t.notes)?;
    for r in &runs {
        entry(&mut t, r, EntryKind::Subagent, format!("role={} task={} ok={} {}", s(r, "role"), s(r, "task_id"), r.get("ok").unwrap_or(&Value::Null), s(r, "brief")), root);
    }
    for r in rows(c, "turn_facts", &session.0, &mut t.notes)? {
        match s(&r, "tool") {
            "user_shell" => entry(&mut t, &r, EntryKind::UserShell, format!("user_shell exit={} paths={}", r.get("exit_code").unwrap_or(&Value::Null), s(&r, "paths")), root),
            "turn_stop" => {
                let detail: Value = serde_json::from_str(s(&r, "detail")).unwrap_or(Value::Null);
                if detail.get("reason").and_then(Value::as_str) == Some("repeated_failure") {
                    let tool = detail.get("tool").and_then(Value::as_str).unwrap_or("");
                    let count = detail.get("count").and_then(Value::as_u64).unwrap_or(0);
                    t.summary.loops.push(LoopFinding { kind: "repeated_failure".into(), tool: sanitize(tool, root), count, first_turn: n(&r, "turn") as u32 });
                    entry(&mut t, &r, EntryKind::Loop, format!("repeated_failure tool={tool} count={count}"), root);
                }
            }
            _ => {}
        }
        if s(&r, "session_id") == session.0 { t.session.turns = t.session.turns.max(n(&r, "turn") as u32); }
    }
    for run in calls.chunk_by(|a, b| s(a, "session_id") == s(b, "session_id") && s(a, "tool") == s(b, "tool") && s(a, "input") == s(b, "input")) {
        if run.len() >= 3 {
            let first = &run[0];
            t.summary.loops.push(LoopFinding { kind: "repeated_call".into(), tool: sanitize(s(first, "tool"), root), count: run.len() as u64, first_turn: n(first, "turn") as u32 });
            entry(&mut t, first, EntryKind::Loop, format!("repeated_call tool={} count={}", s(first, "tool"), run.len()), root);
        }
    }
    for r in rows(c, "errors", &session.0, &mut t.notes)? {
        entry(&mut t, &r, EntryKind::Error, format!("{} {} {}", s(&r, "kind"), s(&r, "code"), s(&r, "message")), root);
    }
    t.timeline.sort_by_key(|e| e.at_ms);
    t.agents = agents_of(&sessions, &runs, root);
    for e in &mut t.timeline {
        e.agent = t.agents.iter().find(|a| a.session == e.session).map(|a| format!("{} {}", a.label, a.display));
    }
    for e in &t.timeline {
        if e.session == t.session.id { t.session.turns = t.session.turns.max(e.turn.unwrap_or(0)); }
    }
    Ok(t)
}
