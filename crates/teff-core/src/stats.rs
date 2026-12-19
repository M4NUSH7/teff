//! The token-efficiency report shared by `/stats` and `teff stats` (proposal 5.4, ADR 0007
//! section 6). Every number is read from `usage_log`, `tool_calls` and `turn_facts`; spend comes
//! from the ledger functions the budget pause uses; nothing is estimated.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{DateTime, Local, Timelike};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Map, Value, json};
use teff_store::{Db, Library, ProjectRef, StorePaths, TeffHome};

use crate::config::{self, Settings};
use crate::lifecycle::LifecycleError;
use crate::lifecycle::budget::{self, SpendScope};
use crate::protocol::{Role, SessionId};

#[derive(Debug, thiserror::Error)]
pub enum StatsError {
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
    #[error(transparent)]
    Budget(#[from] LifecycleError),
    #[error("cannot write the export: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

/// The role as `usage_log.role` and the report name it.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::Orchestrator => "orchestrator",
        Role::Implementor => "implementor",
        Role::Worker => "worker",
        Role::Reviewer => "reviewer",
        Role::Utility => "utility",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Session(SessionId),
    Project,
    All,
}

impl Scope {
    /// `session`, `project` or `all`: the JSON value and the key of the scope.
    pub fn name(&self) -> &'static str {
        match self {
            Scope::Session(_) => "session",
            Scope::Project => "project",
            Scope::All => "all",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Window {
    /// Since local midnight.
    Today,
    Days7,
    Days30,
    All,
}

impl Window {
    pub const ALL: [Window; 4] = [Window::Today, Window::Days7, Window::Days30, Window::All];

    /// The next window in the `w` cycle: today, 7 days, 30 days, all time.
    pub fn next(self) -> Window {
        match self {
            Window::Today => Window::Days7,
            Window::Days7 => Window::Days30,
            Window::Days30 => Window::All,
            Window::All => Window::Today,
        }
    }

    /// `today`, `7d`, `30d`, `all`: file names, JSON and the `--window` flag.
    pub fn slug(self) -> &'static str {
        match self {
            Window::Today => "today",
            Window::Days7 => "7d",
            Window::Days30 => "30d",
            Window::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Window::Today => "today",
            Window::Days7 => "last 7 days",
            Window::Days30 => "last 30 days",
            Window::All => "all time",
        }
    }

    pub fn parse(text: &str) -> Option<Window> {
        Window::ALL.into_iter().find(|w| w.slug() == text)
    }

    /// Start of the window in Unix milliseconds.
    pub fn since_ms(self, now: SystemTime) -> i64 {
        const DAY_MS: i64 = 86_400_000;
        match self {
            Window::Today => local_midnight_ms(now),
            Window::Days7 => unix_ms(now) - 7 * DAY_MS,
            Window::Days30 => unix_ms(now) - 30 * DAY_MS,
            Window::All => 0,
        }
    }
}

fn unix_ms(t: SystemTime) -> i64 {
    DateTime::<Local>::from(t).timestamp_millis()
}

fn local_midnight_ms(now: SystemTime) -> i64 {
    let at = DateTime::<Local>::from(now);
    at.date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|midnight| midnight.and_local_timezone(Local).earliest())
        .map_or_else(
            || at.timestamp_millis() - i64::from(at.time().num_seconds_from_midnight()) * 1000,
            |m| m.timestamp_millis(),
        )
}

fn clock(ms: i64) -> String {
    DateTime::<Local>::from(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms.max(0) as u64))
        .format("%H:%M")
        .to_string()
}

#[derive(Clone, Debug)]
pub struct Query {
    pub scope: Scope,
    pub window: Window,
    pub now: SystemTime,
}

/// One project's database; `All` has one per library project with a `teff.db`.
#[derive(Clone)]
pub struct Source {
    pub project: String,
    pub db: Arc<Db>,
    /// The project's own settings; `None` uses the caller's.
    pub settings: Option<Arc<Settings>>,
}

fn settings_of<'a>(s: &'a Source, fallback: &'a Settings) -> &'a Settings {
    s.settings.as_deref().unwrap_or(fallback)
}

/// The databases `scope` reads: the current project's, or every project's for `All`.
pub fn sources(home: &TeffHome, current: &ProjectRef, scope: &Scope) -> Result<Vec<Source>, StatsError> {
    collect(home, current, None, scope)
}

/// [`sources`] with the running session's own handle for the current project, so writes still
/// queued on it are flushed before reading.
pub fn sources_live(
    home: &TeffHome,
    current: &ProjectRef,
    live: Arc<Db>,
    scope: &Scope,
) -> Result<Vec<Source>, StatsError> {
    collect(home, current, Some(live), scope)
}

fn collect(
    home: &TeffHome,
    current: &ProjectRef,
    live: Option<Arc<Db>>,
    scope: &Scope,
) -> Result<Vec<Source>, StatsError> {
    let library = Library::open(home)?;
    let mut out = Vec::new();
    let mut live = live;
    let rows = match scope {
        Scope::All => library.list()?,
        _ => library.get(&current.id)?.into_iter().collect(),
    };
    for row in rows {
        let is_current = row.id == current.id;
        let db = match live.take_if(|_| is_current) {
            Some(db) => db,
            None => {
                let path = StorePaths::at(row.path.join(".teff").join("state")).memory_db();
                if !path.is_file() {
                    continue;
                }
                Arc::new(Db::open(&path)?)
            }
        };
        let settings = if is_current || !matches!(scope, Scope::All) {
            None
        } else {
            let project = ProjectRef {
                id: row.id.clone(),
                name: row.name.clone(),
                is_git: row.path.join(".git").exists(),
                root: row.path.clone(),
            };
            config::load(home, &project, &library).ok().map(Arc::new)
        };
        out.push(Source { project: row.name, db, settings });
    }
    if out.is_empty() && !matches!(scope, Scope::All) {
        return Err(StatsError::Invalid(format!("{} has no recorded sessions", current.name)));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Dim,
    Ok,
    Warn,
    Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallFilter {
    All,
    Failed,
    Retried,
    FellBack,
    /// A cache miss, of this reason or of any.
    Missed(Option<String>),
    Agent(String),
    SlowFirstToken,
    SlowCall,
    CacheRead,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatLine {
    /// `section.label` with underscores for spaces, unique in a report.
    pub key: String,
    pub label: String,
    pub value: Vec<(String, Tone)>,
    /// What Enter on the line lists.
    pub filter: Option<CallFilter>,
}

impl StatLine {
    pub fn value_text(&self) -> String {
        self.value.iter().map(|(t, _)| t.as_str()).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub name: &'static str,
    pub lines: Vec<StatLine>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelRow {
    pub provider: String,
    pub model: String,
    pub calls: i64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    /// `None` (`n/a`) when no call reported a cache-creation count.
    pub cache_write: Option<i64>,
    pub reasoning: i64,
    pub cost_usd: f64,
    pub cost_uncached_usd: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentRow {
    pub agent: String,
    pub calls: i64,
    pub failed: i64,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    /// `None` (`n/a`) when no call reported a cache-creation count.
    pub cache_write: Option<i64>,
    pub reasoning: i64,
    pub cost_usd: f64,
    pub cost_uncached_usd: f64,
    /// Percent of the input side read from the cache; `None` with no input.
    pub cache_hit_pct: Option<f64>,
    pub cache_off: bool,
    pub fail_pct: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub unpriced_calls: i64,
    pub title: String,
    /// `session`, `project` or `all`.
    pub scope: String,
    /// The window's slug.
    pub window: String,
    /// Local time, RFC 3339.
    pub generated_at: String,
    pub sections: Vec<Section>,
    pub by_agent: Vec<AgentRow>,
    pub by_model: Vec<ModelRow>,
    pub harness: Vec<Value>,
}

impl Report {
    pub fn line(&self, key: &str) -> Option<&StatLine> {
        self.sections.iter().flat_map(|s| &s.lines).find(|l| l.key == key)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CallRow {
    pub at_ms: i64,
    pub project: String,
    pub session: String,
    pub agent: Option<String>,
    pub provider: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    /// Zero when the wire reported no cache-creation count; see `cache_write_known`.
    pub cache_write: i64,
    /// False when `cache_write` is unknown and prints `n/a`.
    pub cache_write_known: bool,
    pub reasoning: i64,
    pub cost_usd: Option<f64>,
    pub cost_uncached_usd: Option<f64>,
    pub ttft_ms: Option<i64>,
    pub latency_ms: Option<i64>,
    pub outcome: String,
    pub error_kind: Option<String>,
    pub retries: i64,
    pub fallback: bool,
    pub cache_miss: Option<String>,
}

/// A failure rate above this percent colours its line `warn`.
const WARN_FAIL_PCT: f64 = 2.5;
/// Compression methods in the order the report lists them (`tool::Method::as_str`).
const METHODS: [&str; 5] = ["truncated", "rewritten", "outline", "collapsed", "pointer"];
const AGENT_ORDER: [&str; 5] = ["orchestrator", "implementor", "worker", "reviewer", "utility"];

// ---------------------------------------------------------------------------------------------
// Reading

// [SOT:store:role-column] Stats reads a call's role from `usage_log.role`.
const CALL_COLUMNS: &str = "u.created_at, u.session_id, u.role, u.provider, u.model_requested,
    u.input, u.output, u.cache_read, u.cache_write, u.reasoning, u.cost_usd, u.cost_uncached_usd,
    u.ttft_ms, u.latency_ms, u.outcome, u.error_kind, u.retries, u.fallback, u.cache_miss,
    u.cache_write_known";

/// A session and its descendants (subagents and handoff successors), not its parent or siblings.
const FAMILY: &str = "WITH RECURSIVE family(id,parent_id,handoff_from) AS (
    SELECT id,parent_id,handoff_from FROM sessions WHERE id=?1 UNION
    SELECT s.id,s.parent_id,s.handoff_from FROM sessions s JOIN family f
      ON s.parent_id=f.id OR s.handoff_from=f.id)";

fn scope_params(q: &Query) -> (Option<String>, i64) {
    match &q.scope {
        Scope::Session(id) => (Some(id.0.clone()), 0),
        _ => (None, q.window.since_ms(q.now)),
    }
}

fn fetch(src: &Source, q: &Query) -> Result<Vec<CallRow>, StatsError> {
    src.db.flush()?;
    let (session, since) = scope_params(q);
    Ok(src.db.read(|c| {
        let mut stmt = c.prepare(&format!(
            "{FAMILY} SELECT {CALL_COLUMNS} FROM usage_log u
             WHERE (?1 IS NULL OR u.session_id IN (SELECT id FROM family)) AND u.created_at >= ?2
             ORDER BY u.created_at DESC, u.id DESC"
        ))?;
        let rows = stmt.query_map(rusqlite::params![session, since], |r| {
            Ok(CallRow {
                at_ms: r.get(0)?,
                project: src.project.clone(),
                session: r.get(1)?,
                agent: r.get(2)?,
                provider: r.get(3)?,
                model: r.get(4)?,
                input: r.get(5)?,
                output: r.get(6)?,
                cache_read: r.get(7)?,
                cache_write: r.get(8)?,
                cache_write_known: r.get(19)?,
                reasoning: r.get(9)?,
                cost_usd: r.get(10)?,
                cost_uncached_usd: r.get(11)?,
                ttft_ms: r.get(12)?,
                latency_ms: r.get(13)?,
                outcome: r.get(14)?,
                error_kind: r.get(15)?,
                retries: r.get(16)?,
                fallback: r.get(17)?,
                cache_miss: r.get(18)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?)
}

fn harness_rows(sources: &[Source], q: &Query) -> Result<Vec<Value>, StatsError> {
    let (session, since) = scope_params(q);
    let mut rows = Vec::new();
    for src in sources {
        src.db.flush()?;
        rows.extend(src.db.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{FAMILY} SELECT session_id, turn, harness FROM turn_state
                 WHERE (?1 IS NULL OR session_id IN (SELECT id FROM family)) AND created_ms >= ?2
                 ORDER BY session_id, turn"
            ))?;
            let found = stmt.query_map(rusqlite::params![session, since], |r| {
                let controls: Value = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_else(|_| json!({}));
                Ok(json!({"project": src.project, "session": r.get::<_, String>(0)?, "turn": r.get::<_, u32>(1)?, "controls": controls}))
            })?;
            Ok(found.collect::<rusqlite::Result<Vec<_>>>()?)
        })?);
    }
    Ok(rows)
}

fn fetch_all(src: &[Source], q: &Query) -> Result<Vec<CallRow>, StatsError> {
    let mut rows = Vec::new();
    for s in src {
        rows.extend(fetch(s, q)?);
    }
    rows.sort_by_key(|r| Reverse(r.at_ms));
    Ok(rows)
}

fn matches(filter: &CallFilter, r: &CallRow) -> bool {
    match filter {
        CallFilter::All => true,
        CallFilter::Failed => r.outcome == "failed",
        CallFilter::Retried => r.retries > 0,
        CallFilter::FellBack => r.fallback,
        CallFilter::Missed(None) => r.cache_miss.is_some(),
        CallFilter::Missed(Some(reason)) => r.cache_miss.as_deref() == Some(reason),
        CallFilter::Agent(agent) => r.agent.as_deref() == Some(agent),
        CallFilter::SlowFirstToken => r.outcome == "ok" && r.ttft_ms.is_some(),
        CallFilter::SlowCall => r.outcome == "ok" && r.latency_ms.is_some(),
        CallFilter::CacheRead => r.cache_read > 0,
    }
}

/// The calls behind a line: newest first, slowest first for the speed filters, at most `limit`.
pub fn calls(
    src: &[Source],
    q: &Query,
    filter: &CallFilter,
    limit: usize,
) -> Result<Vec<CallRow>, StatsError> {
    let mut rows: Vec<CallRow> = fetch_all(src, q)?.into_iter().filter(|r| matches(filter, r)).collect();
    match filter {
        CallFilter::SlowFirstToken => rows.sort_by_key(|r| Reverse(r.ttft_ms)),
        CallFilter::SlowCall => rows.sort_by_key(|r| Reverse(r.latency_ms)),
        _ => {}
    }
    rows.truncate(limit);
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------
// The report

#[derive(Default)]
struct Totals {
    unpriced_calls: i64,
    calls: i64,
    failed: i64,
    retried: i64,
    fell_back: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    /// Sum over the calls that reported a creation count.
    cache_write: i64,
    cache_write_unknown: i64,
    reasoning: i64,
    cost: f64,
    uncached: f64,
    /// Calls that carry both costs, whose difference is the saving.
    saved: Option<f64>,
}

impl Totals {
    fn of<'a>(rows: impl Iterator<Item = &'a CallRow>) -> Totals {
        let mut t = Totals::default();
        for r in rows {
            t.calls += 1;
            t.failed += i64::from(r.outcome == "failed");
            t.retried += r.retries;
            t.fell_back += i64::from(r.fallback);
            t.input += r.input;
            t.output += r.output;
            t.cache_read += r.cache_read;
            t.cache_write += if r.cache_write_known { r.cache_write } else { 0 };
            t.cache_write_unknown += i64::from(!r.cache_write_known);
            t.reasoning += r.reasoning;
            t.cost += r.cost_usd.unwrap_or(0.0);
            t.unpriced_calls += i64::from(
                r.cost_usd.is_none() && r.outcome == "ok" && r.input + r.output + r.cache_read + r.cache_write + r.reasoning > 0,
            );
            t.uncached += r.cost_uncached_usd.unwrap_or(0.0);
            if let (Some(cost), Some(uncached)) = (r.cost_usd, r.cost_uncached_usd) {
                *t.saved.get_or_insert(0.0) += uncached - cost;
            }
        }
        t
    }

    /// `None` when every call's cache write is unknown.
    fn cache_write_sum(&self) -> Option<i64> {
        (self.cache_write_unknown < self.calls.max(1)).then_some(self.cache_write)
    }

    fn input_side(&self) -> i64 {
        self.input + self.cache_read + self.cache_write
    }

    fn hit_pct(&self) -> Option<f64> {
        (self.input_side() > 0).then(|| self.cache_read as f64 * 100.0 / self.input_side() as f64)
    }

    fn fail_pct(&self) -> f64 {
        if self.calls == 0 { 0.0 } else { self.failed as f64 * 100.0 / self.calls as f64 }
    }
}

fn plain(text: impl Into<String>) -> Vec<(String, Tone)> {
    vec![(text.into(), Tone::Plain)]
}

fn dash() -> Vec<(String, Tone)> {
    plain("-")
}

fn line(section: &str, label: &str, value: Vec<(String, Tone)>, filter: CallFilter) -> StatLine {
    StatLine {
        key: format!("{}.{}", section.replace(' ', "_"), label.replace(' ', "_")),
        label: label.into(),
        value,
        filter: Some(filter),
    }
}

/// `$1.20`, `$0.0042`: cents above a cent, four decimals below.
fn money(v: f64) -> String {
    if v != 0.0 && v.abs() < 0.01 {
        format!("${v:.4}")
    } else if v < 0.0 {
        format!("-${:.2}", -v)
    } else {
        format!("${v:.2}")
    }
}

/// Thousands separators.
fn count(n: i64) -> String {
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// `1.2M`, `340k`, `812`.
fn kilo(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{}k", (n as f64 / 1e3).round() as i64)
    } else {
        n.to_string()
    }
}

fn seconds(ms: i64) -> String {
    let s = ms as f64 / 1000.0;
    if s < 9.95 { format!("{s:.1}s") } else { format!("{}s", s.round() as i64) }
}

/// The nearest-rank percentile (`p` in 0..=1) of `sorted`.
fn rank(sorted: &[i64], p: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let at = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    Some(sorted[at - 1])
}

fn spread(mut values: Vec<i64>) -> Vec<(String, Tone)> {
    values.sort_unstable();
    match (rank(&values, 0.5), rank(&values, 0.95)) {
        (Some(median), Some(p95)) => plain(format!("{} median · {} p95", seconds(median), seconds(p95))),
        _ => dash(),
    }
}

fn percent_text(part: i64, whole: i64) -> String {
    if whole <= 0 { "0.0%".into() } else { format!("{:.1}%", part as f64 * 100.0 / whole as f64) }
}

fn joined(parts: Vec<Vec<(String, Tone)>>) -> Vec<(String, Tone)> {
    let mut out = Vec::new();
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push((" · ".to_string(), Tone::Dim));
        }
        out.extend(part);
    }
    out
}

/// What the `savings` section reads from `turn_facts` and `tool_calls`.
#[derive(Default)]
struct Facts {
    methods: Vec<(String, i64, i64, i64)>,
    bytes_before: i64,
    bytes_after: i64,
    narration: i64,
    findings: i64,
    duplicate_reads: i64,
    failed_edits: i64,
    tools: i64,
    tools_failed: i64,
    tools_denied: i64,
    sessions: i64,
}

fn read_facts(c: &Connection, q: &Query) -> teff_store::Result<Facts> {
    let (session, since) = scope_params(q);
    let mut f = Facts::default();
    let filter = "(?1 IS NULL OR session_id IN (SELECT id FROM family)) AND created_at >= ?2";
    let params = rusqlite::params![session, since];
    let mut stmt = c.prepare(&format!(
        "{FAMILY} SELECT compression, COUNT(*), COALESCE(SUM(bytes_before), 0), COALESCE(SUM(bytes_after), 0)
         FROM turn_facts WHERE kind = 'tool' AND compression IS NOT NULL AND {filter} GROUP BY compression"
    ))?;
    for row in stmt.query_map(params, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))? {
        f.methods.push(row?);
    }
    (f.bytes_before, f.bytes_after) = c.query_row(
        &format!(
            "{FAMILY} SELECT COALESCE(SUM(bytes_before), 0), COALESCE(SUM(bytes_after), 0) FROM turn_facts
             WHERE kind = 'tool' AND bytes_before IS NOT NULL AND {filter}"
        ),
        params,
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut stmt = c.prepare(&format!(
        "{FAMILY} SELECT detail FROM turn_facts WHERE kind = 'turn' AND detail IS NOT NULL AND {filter}"
    ))?;
    for detail in stmt.query_map(params, |r| r.get::<_, String>(0))? {
        if let Ok(v) = serde_json::from_str::<Value>(&detail?) {
            let n = |key: &str| v.get(key).and_then(Value::as_i64).unwrap_or(0);
            f.narration += n("narration_chars");
            f.findings += n("finding_chars");
            f.duplicate_reads += n("duplicate_reads");
            f.failed_edits += n("failed_edits");
        }
    }
    (f.tools, f.tools_failed, f.tools_denied) = c.query_row(
        &format!(
            "{FAMILY} SELECT COUNT(*), COALESCE(SUM(status = 'failed'), 0), COALESCE(SUM(status = 'denied'), 0)
             FROM tool_calls WHERE {filter}"
        ),
        params,
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    f.sessions = c.query_row(
        "SELECT COUNT(*) FROM sessions WHERE parent_id IS NULL AND created_at >= ?1",
        [since],
        |r| r.get(0),
    )?;
    Ok(f)
}

/// The `budget today` value: the sessions that spent today, with the limit of those that have one.
fn budget_today(src: &[Source], q: &Query, settings: &Settings) -> Result<Vec<(String, Tone)>, StatsError> {
    if let Scope::Session(id) = &q.scope {
        let Some(first) = src.first() else { return Ok(dash()) };
        let state = budget::state(&first.db, id, settings_of(first, settings))?;
        return Ok(plain(match state.limit_usd {
            Some(limit) => format!("{} of {}", money(state.spent_usd), money(limit)),
            None => "no limit".into(),
        }));
    }
    let midnight = local_midnight_ms(q.now);
    let (mut limited, mut unlimited, mut any) = (Vec::new(), false, false);
    for s in src {
        s.db.flush()?;
        // The top-level session of each session that spent today.
        let roots: Vec<String> = s.db.read(|c| {
            let mut stmt = c.prepare(
                "WITH RECURSIVE up(root, parent, handoff) AS (
                   SELECT s.id, s.parent_id, s.handoff_from FROM sessions s
                     WHERE s.id IN (SELECT DISTINCT session_id FROM usage_log WHERE created_at >= ?1)
                   UNION SELECT p.id, p.parent_id, p.handoff_from FROM up JOIN sessions p
                     ON p.id=up.parent OR p.id=up.handoff)
                 SELECT DISTINCT root FROM up WHERE parent IS NULL AND handoff IS NULL",
            )?;
            Ok(stmt.query_map([midnight], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
        })?;
        let (mut spent, mut limit, mut has_limit) = (0.0, 0.0, false);
        for root in roots {
            any = true;
            let state = budget::state(&s.db, &SessionId(root), settings_of(s, settings))?;
            match state.limit_usd {
                Some(l) => {
                    spent += state.spent_usd;
                    limit += l;
                    has_limit = true;
                }
                None => unlimited = true,
            }
        }
        if has_limit {
            limited.push(format!("{} of {} ({})", money(spent), money(limit), s.project));
        }
    }
    if !any {
        return Ok(dash());
    }
    if limited.is_empty() {
        return Ok(plain("no limit"));
    }
    if unlimited {
        limited.push("no limit elsewhere".into());
    }
    Ok(plain(limited.join(", ")))
}

fn total_spend(src: &[Source], q: &Query) -> Result<f64, StatsError> {
    let mut total = 0.0;
    for s in src {
        total += match (&q.scope, q.window) {
            (Scope::Session(id), _) => budget::descendants_usd(&s.db, id)?,
            (_, Window::All) => budget::spent_usd(&s.db, SpendScope::All)?,
            (_, w) => budget::spent_usd(&s.db, SpendScope::Since { since_ms: w.since_ms(q.now) })?,
        };
    }
    Ok(total)
}

fn title(src: &[Source], q: &Query) -> Result<String, StatsError> {
    Ok(match &q.scope {
        Scope::Session(id) => {
            let started: Option<i64> = match src.first() {
                Some(s) => s.db.read(|c| {
                    Ok(c.query_row("SELECT created_at FROM sessions WHERE id = ?1", [&id.0], |r| r.get(0)).optional()?)
                })?,
                None => None,
            };
            match started {
                Some(at) => format!("this session · since {}", clock(at)),
                None => "this session".into(),
            }
        }
        Scope::Project => {
            format!("project {} · {}", src.first().map_or("-", |s| s.project.as_str()), q.window.label())
        }
        Scope::All => format!("all projects · {}", q.window.label()),
    })
}

fn agent_rank(agent: &str) -> (usize, String) {
    (AGENT_ORDER.iter().position(|a| *a == agent).unwrap_or(AGENT_ORDER.len()), agent.to_string())
}

fn config_role(agent: &str) -> Option<config::Role> {
    use config::Role as R;
    [R::Orchestrator, R::Implementor, R::Worker, R::Reviewer, R::Utility]
        .into_iter()
        .find(|r| r.as_str() == agent)
}

pub fn report(src: &[Source], q: &Query, settings: &Settings) -> Result<Report, StatsError> {
    let rows = fetch_all(src, q)?;
    let t = Totals::of(rows.iter());
    let mut extra = Facts::default();
    for s in src {
        let f = s.db.read(|c| read_facts(c, q))?;
        extra.methods.extend(f.methods);
        extra.bytes_before += f.bytes_before;
        extra.bytes_after += f.bytes_after;
        extra.narration += f.narration;
        extra.findings += f.findings;
        extra.duplicate_reads += f.duplicate_reads;
        extra.failed_edits += f.failed_edits;
        extra.tools += f.tools;
        extra.tools_failed += f.tools_failed;
        extra.tools_denied += f.tools_denied;
        extra.sessions += f.sessions;
    }
    let mut methods: BTreeMap<String, (i64, i64, i64)> = BTreeMap::new();
    for (name, n, before, after) in std::mem::take(&mut extra.methods) {
        let e = methods.entry(name).or_default();
        *e = (e.0 + n, e.1 + before, e.2 + after);
    }

    // spend
    let total = total_spend(src, q)?;
    let mut spend = vec![line("spend", "total", plain(money(total)), CallFilter::All)];
    if t.unpriced_calls > 0 {
        spend.push(line(
            "spend", "unpriced",
            vec![(format!("{} calls unpriced, not counted", t.unpriced_calls), Tone::Warn)],
            CallFilter::All,
        ));
    }
    if !matches!(q.scope, Scope::Session(_)) {
        spend.push(line("spend", "sessions", plain(count(extra.sessions)), CallFilter::All));
    }
    spend.push(line("spend", "budget today", budget_today(src, q, settings)?, CallFilter::All));
    spend.push(line(
        "spend",
        "per call",
        if t.calls > 0 { plain(money(total / t.calls as f64)) } else { dash() },
        CallFilter::All,
    ));

    // cache
    let mut reasons: BTreeMap<&str, i64> = BTreeMap::new();
    for r in &rows {
        if let Some(reason) = r.cache_miss.as_deref() {
            *reasons.entry(reason).or_default() += 1;
        }
    }
    let mut reasons: Vec<(&str, i64)> = reasons.into_iter().collect();
    reasons.sort_by_key(|(name, n)| (Reverse(*n), *name));
    let misses = if reasons.is_empty() {
        plain("none")
    } else {
        joined(reasons.iter().map(|(name, n)| plain(format!("{} {n}", name.replace('_', " ")))).collect())
    };
    let saved = match t.saved {
        Some(v) => {
            let tone = if v > 0.0 { Tone::Ok } else { Tone::Plain };
            vec![(money(v), tone), (" after write costs".to_string(), Tone::Dim)]
        }
        None => dash(),
    };
    let cache = vec![
        line(
            "cache",
            "hit rate",
            t.hit_pct().map_or_else(dash, |p| plain(format!("{p:.0}%"))),
            CallFilter::CacheRead,
        ),
        line("cache", "saved", saved, CallFilter::CacheRead),
        line("cache", "misses", misses, CallFilter::Missed(None)),
    ];

    // calls
    let fail_tone = if t.fail_pct() > WARN_FAIL_PCT { Tone::Warn } else { Tone::Plain };
    let failed = if t.calls == 0 {
        dash()
    } else {
        vec![(format!("{} ({:.1}%)", t.failed, t.fail_pct()), fail_tone)]
    };
    let calls_section = vec![
        line("calls", "model calls", plain(count(t.calls)), CallFilter::All),
        line("calls", "failed", failed, CallFilter::Failed),
        line("calls", "retried", plain(count(t.retried)), CallFilter::Retried),
        line("calls", "fell back", plain(count(t.fell_back)), CallFilter::FellBack),
        line(
            "calls",
            "tool calls",
            plain(format!(
                "{} · {} failed · {} denied",
                count(extra.tools),
                extra.tools_failed,
                extra.tools_denied
            )),
            CallFilter::All,
        ),
    ];

    // speed
    let ok = || rows.iter().filter(|r| r.outcome == "ok");
    let speed = vec![
        line("speed", "first token", spread(ok().filter_map(|r| r.ttft_ms).collect()), CallFilter::SlowFirstToken),
        line("speed", "whole call", spread(ok().filter_map(|r| r.latency_ms).collect()), CallFilter::SlowCall),
    ];

    // tokens
    let tokens = vec![
        line("tokens", "in", plain(kilo(t.input)), CallFilter::All),
        line("tokens", "out", plain(kilo(t.output)), CallFilter::All),
        line("tokens", "cached", plain(kilo(t.cache_read)), CallFilter::CacheRead),
        line("tokens", "cache write", plain(t.cache_write_sum().map_or_else(|| "n/a".to_string(), kilo)), CallFilter::All),
        line("tokens", "reasoning", plain(kilo(t.reasoning)), CallFilter::All),
    ];

    // savings
    let mut savings = vec![line(
        "savings",
        "narration",
        plain(percent_text(extra.narration, extra.narration + extra.findings)),
        CallFilter::All,
    )];
    for method in METHODS {
        if let Some((n, before, after)) = methods.get(method) {
            savings.push(line(
                "savings",
                method,
                plain(format!("{n} results · bytes {before} → {after}")),
                CallFilter::All,
            ));
        }
    }
    let saved_bytes = extra.bytes_before.saturating_sub(extra.bytes_after);
    savings.push(line(
        "savings",
        "session saving",
        plain(format!(
            "{} ({saved_bytes} of {} tool-result bytes)",
            percent_text(saved_bytes, extra.bytes_before),
            extra.bytes_before
        )),
        CallFilter::All,
    ));
    savings.push(line(
        "savings",
        "wasted",
        plain(format!("duplicate reads {} · failed edits {}", extra.duplicate_reads, extra.failed_edits)),
        CallFilter::All,
    ));

    // by agent
    let mut agents: Vec<&str> = rows.iter().filter_map(|r| r.agent.as_deref()).collect();
    agents.sort_by_key(|a| agent_rank(a));
    agents.dedup();
    let mut by_agent = Vec::new();
    let mut agent_lines = Vec::new();
    for agent in agents {
        let a = Totals::of(rows.iter().filter(|r| r.agent.as_deref() == Some(agent)));
        let cache_off = config_role(agent).is_some_and(|role| {
            src.iter().all(|s| !config::cache::policy(settings_of(s, settings), role).enabled)
        });
        let hit = if cache_off {
            "cache off".to_string()
        } else {
            a.hit_pct().map_or_else(|| "cache -".to_string(), |p| format!("cache {p:.0}%"))
        };
        let tone = if a.fail_pct() > WARN_FAIL_PCT { Tone::Warn } else { Tone::Plain };
        agent_lines.push(line(
            "by agent",
            agent,
            joined(vec![
                plain(money(a.cost)),
                plain(hit),
                vec![(format!("fails {:.1}%", a.fail_pct()), tone)],
            ]),
            CallFilter::Agent(agent.to_string()),
        ));
        by_agent.push(AgentRow {
            agent: agent.to_string(),
            calls: a.calls,
            failed: a.failed,
            input: a.input,
            output: a.output,
            cache_read: a.cache_read,
            cache_write: a.cache_write_sum(),
            reasoning: a.reasoning,
            cost_usd: a.cost,
            cost_uncached_usd: a.uncached,
            cache_hit_pct: a.hit_pct(),
            cache_off,
            fail_pct: a.fail_pct(),
        });
    }

    // by model
    let mut models: BTreeMap<(String, String), Totals> = BTreeMap::new();
    let mut keys: Vec<(String, String)> = rows.iter().map(|r| (r.provider.clone(), r.model.clone())).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let m = Totals::of(rows.iter().filter(|r| r.provider == key.0 && r.model == key.1));
        models.insert(key, m);
    }
    let mut by_model: Vec<ModelRow> = models
        .into_iter()
        .map(|((provider, model), m)| ModelRow {
            provider,
            model,
            calls: m.calls,
            input: m.input,
            output: m.output,
            cache_read: m.cache_read,
            cache_write: m.cache_write_sum(),
            reasoning: m.reasoning,
            cost_usd: m.cost,
            cost_uncached_usd: m.uncached,
        })
        .collect();
    by_model.sort_by(|a, b| b.cost_usd.total_cmp(&a.cost_usd));

    let mut sections = vec![
        Section { name: "spend", lines: spend },
        Section { name: "cache", lines: cache },
        Section { name: "calls", lines: calls_section },
        Section { name: "speed", lines: speed },
        Section { name: "tokens", lines: tokens },
        Section { name: "savings", lines: savings },
    ];
    if !agent_lines.is_empty() {
        sections.push(Section { name: "by agent", lines: agent_lines });
    }
    Ok(Report {
        unpriced_calls: t.unpriced_calls,
        title: title(src, q)?,
        scope: q.scope.name().into(),
        window: if matches!(q.scope, Scope::Session(_)) { "today" } else { q.window.slug() }.into(),
        generated_at: DateTime::<Local>::from(q.now).to_rfc3339(),
        sections,
        by_agent,
        by_model,
        harness: harness_rows(src, q)?,
    })
}

// ---------------------------------------------------------------------------------------------
// Forms: text, JSON, CSV

/// `label  value` lines under bare section titles.
pub fn text(r: &Report) -> Vec<String> {
    let mut out = Vec::new();
    for s in &r.sections {
        out.push(s.name.to_string());
        out.extend(s.lines.iter().map(|l| format!("{}  {}", l.label, l.value_text())));
    }
    out
}

pub fn json(r: &Report, calls: &[CallRow]) -> Value {
    let mut sections = Map::new();
    for s in &r.sections {
        let lines: Map<String, Value> =
            s.lines.iter().map(|l| (l.label.clone(), Value::String(l.value_text()))).collect();
        sections.insert(s.name.to_string(), Value::Object(lines));
    }
    json!({
        "unpriced_calls": r.unpriced_calls,
        "scope": r.scope,
        "window": r.window,
        "generated_at": r.generated_at,
        "sections": sections,
        "by_agent": r.by_agent,
        "by_model": r.by_model,
        "calls": calls,
        "harness": r.harness,
    })
}

const CSV_CALL_COLUMNS: [&str; 20] = [
    "at_ms", "project", "session", "agent", "provider", "model", "input", "output", "cache_read",
    "cache_write", "reasoning", "cost_usd", "cost_uncached_usd", "ttft_ms", "latency_ms", "outcome",
    "error_kind", "retries", "fallback", "cache_miss",
];

/// RFC 4180: a field with a comma, quote or line break is quoted, quotes doubled.
fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map(ToString::to_string).unwrap_or_default()
}

fn csv_call(c: &CallRow) -> Vec<String> {
    vec![
        c.at_ms.to_string(),
        c.project.clone(),
        c.session.clone(),
        opt(&c.agent),
        c.provider.clone(),
        c.model.clone(),
        c.input.to_string(),
        c.output.to_string(),
        c.cache_read.to_string(),
        if c.cache_write_known { c.cache_write.to_string() } else { "n/a".to_string() },
        c.reasoning.to_string(),
        opt(&c.cost_usd),
        opt(&c.cost_uncached_usd),
        opt(&c.ttft_ms),
        opt(&c.latency_ms),
        c.outcome.clone(),
        opt(&c.error_kind),
        c.retries.to_string(),
        u8::from(c.fallback).to_string(),
        opt(&c.cache_miss),
    ]
}

/// One CSV: the header, a `summary` record per line, an `agent` and a `model` record per row
/// (their call columns hold totals), then a `call` record per call.
pub fn csv(r: &Report, calls: &[CallRow]) -> String {
    let mut out = String::new();
    let mut put = |record: &str, section: &str, name: &str, value: &str, call: Vec<String>| {
        let mut fields = vec![record.to_string(), section.to_string(), name.to_string(), value.to_string()];
        fields.extend(call);
        out.push_str(&fields.iter().map(|f| csv_field(f)).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    };
    let header: Vec<String> = CSV_CALL_COLUMNS.iter().map(|c| (*c).to_string()).collect();
    put("record", "section", "name", "value", header);
    let blank = || vec![String::new(); CSV_CALL_COLUMNS.len()];
    for s in &r.sections {
        for l in &s.lines {
            put("summary", s.name, &l.label, &l.value_text(), blank());
        }
    }
    let totals = |agent: &str, provider: &str, model: &str, sums: [Option<i64>; 5], cost: f64, uncached: f64| {
        let mut row = blank();
        row[3] = agent.into();
        row[4] = provider.into();
        row[5] = model.into();
        for (i, v) in sums.iter().enumerate() {
            row[6 + i] = v.map_or_else(|| "n/a".to_string(), |v| v.to_string());
        }
        row[11] = cost.to_string();
        row[12] = uncached.to_string();
        row
    };
    for a in &r.by_agent {
        let sums = [Some(a.input), Some(a.output), Some(a.cache_read), a.cache_write, Some(a.reasoning)];
        let row = totals(&a.agent, "", "", sums, a.cost_usd, a.cost_uncached_usd);
        put("agent", "by agent", &a.agent, &a.cost_usd.to_string(), row);
    }
    for m in &r.by_model {
        let sums = [Some(m.input), Some(m.output), Some(m.cache_read), m.cache_write, Some(m.reasoning)];
        let row = totals("", &m.provider, &m.model, sums, m.cost_usd, m.cost_uncached_usd);
        put("model", "by model", &format!("{}/{}", m.provider, m.model), &m.cost_usd.to_string(), row);
    }
    for c in calls {
        put("call", "", "", "", csv_call(c));
    }
    out
}

fn slug(src: &[Source], q: &Query) -> String {
    match &q.scope {
        Scope::Session(id) => format!("session-{}", id.0.chars().take(4).collect::<String>()),
        Scope::Project => src.first().map_or_else(|| "project".into(), |s| s.project.clone()),
        Scope::All => "all".into(),
    }
}

/// Writes `stats-{slug}-{window}-{date}.csv` and `.json` into `dir`: every section, agent, model
/// and call of the scope and window.
pub fn export(src: &[Source], q: &Query, settings: &Settings, dir: &Path) -> Result<[PathBuf; 2], StatsError> {
    let report = report(src, q, settings)?;
    let rows = fetch_all(src, q)?;
    std::fs::create_dir_all(dir)?;
    let window = if matches!(q.scope, Scope::Session(_)) { Window::Today } else { q.window };
    let stem = format!(
        "stats-{}-{}-{}",
        slug(src, q),
        window.slug(),
        DateTime::<Local>::from(q.now).format("%Y-%m-%d")
    );
    let csv_path = dir.join(format!("{stem}.csv"));
    let json_path = dir.join(format!("{stem}.json"));
    std::fs::write(&csv_path, csv(&report, &rows))?;
    let body = serde_json::to_string_pretty(&json(&report, &rows)).map_err(|e| StatsError::Invalid(e.to_string()))?;
    std::fs::write(&json_path, body)?;
    Ok([csv_path, json_path])
}
