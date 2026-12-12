//! The turn compiler: a mechanical summary of each turn, and the scribe run at the configured triggers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_gate::ask::Asker;
use teff_gate::judge::Redactor;
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, Usage};
use teff_store::{Db, new_id, now_ms, rows};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::scribe::{self, ScribeError, ScribeSpan};
use super::{MAX_CONTENT, MemoryStore, ModelsCell, RunMark, RunRecord, tagging};
use crate::config::CompileConfig;
use crate::facts::{Fact, FactKind, Facts, TurnSummary};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::models::{Models, PickError, Picked};
use crate::protocol::{Role, SessionId};
use crate::sot::SotState;

/// How long a session end waits for summaries still being written.
const SETTLE: Duration = Duration::from_secs(30);
/// Prompts one scribe span reads; a full span means more may be pending.
const SPAN_PROMPTS: usize = 30;

/// `status` and `summary` from the facts alone, for when no model answered.
pub fn mechanical_summary(facts: &[Fact]) -> (String, String) {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for tool in facts.iter().filter(|f| f.kind == FactKind::Tool).filter_map(|f| f.tool.as_deref()) {
        match counts.iter_mut().find(|(name, _)| *name == tool) {
            Some((_, n)) => *n += 1,
            None => counts.push((tool, 1)),
        }
    }
    let mut text = if counts.is_empty() {
        "tools: none".to_string()
    } else {
        let listed: Vec<String> = counts.iter().map(|(name, n)| format!("{name} {n}")).collect();
        format!("tools: {}", listed.join(", "))
    };
    let error = facts
        .iter()
        .filter_map(|f| f.error.as_deref())
        .map(|e| e.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|e| !e.is_empty());
    let status = if error.is_some() { "FAILURE" } else { "INFO" };
    if let Some(e) = error {
        text.push_str(&format!("; error: {e}"));
    }
    (status.to_string(), text.chars().take(MAX_CONTENT).collect::<String>().trim_end().to_string())
}

struct Inner {
    db: Arc<Db>,
    facts: Arc<Facts>,
    models: Arc<ModelsCell>,
    sot: Option<Arc<SotState>>,
    asker: OnceLock<Arc<Asker>>,
    redactor: OnceLock<Arc<dyn Redactor>>,
    /// Background tasks with the session that started each.
    tasks: Mutex<Vec<(String, JoinHandle<()>)>>,
    sessions: Mutex<HashMap<String, CompileSession>>,
    /// The project root set by `with_root`.
    root: Mutex<PathBuf>,
    summaries: tokio::sync::Mutex<()>,
    compiling: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct CompileSession {
    root: PathBuf,
    last_turn: u32,
    idle: Option<JoinHandle<()>>,
}

/// The run's models, keeping the failover notices a call drains so they can be recorded.
struct Noting<'a> {
    inner: &'a dyn Models,
    notices: Mutex<Vec<String>>,
}

impl Models for Noting<'_> {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn key_in_use(&self, key: &ModelKey) -> Option<String> {
        self.inner.key_in_use(key)
    }

    fn report_used(&self, key: &ModelKey, used: Option<&str>, err: &ProviderError) {
        self.inner.report_used(key, used, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn is_fallback(&self, role: Role, key: &ModelKey) -> bool {
        self.inner.is_fallback(role, key)
    }

    fn take_notices(&self) -> Vec<String> {
        let notices = self.inner.take_notices();
        self.notices.lock().unwrap_or_else(|p| p.into_inner()).extend(notices.iter().cloned());
        notices
    }
}

/// Summarises turns in the background and runs the scribe at the configured triggers.
pub struct TurnCompiler {
    inner: Arc<Inner>,
    triggers: CompileConfig,
    budget: Duration,
}

impl TurnCompiler {
    pub fn new(
        db: Arc<Db>,
        facts: Arc<Facts>,
        models: Arc<ModelsCell>,
        sot: Option<Arc<SotState>>,
    ) -> Self {
        TurnCompiler {
            inner: Arc::new(Inner {
                db,
                facts,
                models,
                sot,
                asker: OnceLock::new(),
                redactor: OnceLock::new(),
                tasks: Mutex::new(Vec::new()),
                sessions: Mutex::new(HashMap::new()),
                root: Mutex::new(PathBuf::new()),
                summaries: tokio::sync::Mutex::new(()),
                compiling: tokio::sync::Mutex::new(()),
            }),
            triggers: CompileConfig::default(),
            budget: SETTLE,
        }
    }

    /// The `[memory.compile]` triggers; zero and false disable individual triggers.
    pub fn with_triggers(mut self, triggers: CompileConfig) -> Self {
        self.triggers = triggers;
        self
    }

    /// The project root a session without its own root compiles against.
    pub fn with_root(self, root: PathBuf) -> Self {
        *self.inner.root.lock().unwrap_or_else(|p| p.into_inner()) = root;
        self
    }

    /// The asker `tags_for_span` asks with; without one the path rules alone tag a span.
    pub fn with_asker(self, asker: Arc<Asker>) -> Self {
        let _ = self.inner.asker.set(asker);
        self
    }

    /// The redactor the scribe's rows pass through before they are stored.
    pub fn with_redactor(self, redactor: Arc<dyn Redactor>) -> Self {
        let _ = self.inner.redactor.set(redactor);
        self
    }

    /// Total time one compile trigger may take; half a minute by default.
    pub fn with_budget(mut self, budget: Duration) -> Self {
        self.budget = budget;
        self
    }

    /// Compiles the session's turns that have no summary yet, and waits for it.
    pub async fn run_pending(&self, session: &SessionId) {
        self.inner.run_pending(session).await;
    }

    /// Waits for the compile tasks started so far, at most the budget (half a minute by default).
    pub async fn idle(&self) {
        self.wait_tasks(None).await;
    }

    /// Waits for the tasks of `session` (all sessions when none), then leaves what is still
    /// running to finish: a task is never aborted, and no other session's task is waited for.
    async fn wait_tasks(&self, session: Option<&SessionId>) {
        let tasks: Vec<JoinHandle<()>> = {
            let mut all = self.inner.tasks.lock().unwrap_or_else(|p| p.into_inner());
            let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *all)
                .into_iter()
                .partition(|(owner, _)| session.is_none_or(|s| *owner == s.0));
            *all = rest;
            mine.into_iter().map(|(_, task)| task).collect()
        };
        let deadline = Instant::now() + self.budget;
        for mut task in tasks {
            let _ = tokio::time::timeout_at(deadline, &mut task).await;
        }
    }

    fn start(&self, session: &SessionId, compile: bool) {
        let (inner, budget, sid) = (self.inner.clone(), self.budget, session.clone());
        self.track(session, async move {
            inner.run_pending(&sid).await;
            if compile {
                inner.compile_memory(&sid, Instant::now() + budget, false).await;
            }
        });
    }

    /// Runs `work` in the background as a task of `session`.
    fn track(&self, session: &SessionId, work: impl Future<Output = ()> + Send + 'static) {
        let task = tokio::spawn(work);
        let mut tasks = self.inner.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.retain(|(_, t)| !t.is_finished());
        tasks.push((session.0.clone(), task));
    }

    fn cancel_idle(&self, session: &SessionId) {
        if let Some(state) = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&session.0)
            && let Some(task) = state.idle.take()
        {
            task.abort();
        }
    }

    fn arm_idle(&self, session: &SessionId) {
        self.cancel_idle(session);
        if self.triggers.idle_minutes == 0 {
            return;
        }
        let delay = Duration::from_secs(u64::from(self.triggers.idle_minutes) * 60);
        let (inner, sid, budget) = (Arc::downgrade(&self.inner), session.clone(), self.budget);
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(inner) = inner.upgrade() {
                inner.run_pending(&sid).await;
                inner.compile_memory(&sid, Instant::now() + budget, false).await;
            }
        });
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(session.0.clone())
            .or_default()
            .idle = Some(task);
    }
}

impl Hook for TurnCompiler {
    fn name(&self) -> &str {
        "turn-compiler"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(
            kind,
            HookKind::SessionStart
                | HookKind::UserPrompt
                | HookKind::PostTool
                | HookKind::TurnEnd
                | HookKind::Checkpoint
                | HookKind::PreCompact
                | HookKind::SessionEnd
        )
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::SessionStart {
                    session,
                    root,
                    resumed,
                    ..
                } => {
                    self.cancel_idle(session);
                    self.inner
                        .sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(
                            session.0.clone(),
                            CompileSession {
                                root: PathBuf::from(root),
                                ..Default::default()
                            },
                        );
                    // Writes the span a crashed earlier session left behind.
                    let (inner, sid, resumed, budget) = (self.inner.clone(), session.clone(), *resumed, self.budget);
                    self.track(session, async move { inner.recover(&sid, resumed, Instant::now() + budget).await });
                }
                HookEvent::UserPrompt { session, .. } => self.cancel_idle(session),
                HookEvent::PostTool {
                    session,
                    turn,
                    touched,
                    ..
                } if !touched.is_empty() => {
                    let mut fact = Fact::new(FactKind::Hook);
                    fact.tool = Some("memory-changes".into());
                    fact.paths = touched.clone();
                    self.inner.facts.record(session, *turn, fact);
                }
                HookEvent::TurnEnd { session, turn } => {
                    let compile = {
                        let mut sessions = self
                            .inner
                            .sessions
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        let state = sessions.entry(session.0.clone()).or_default();
                        let fresh = *turn > state.last_turn;
                        state.last_turn = state.last_turn.max(*turn);
                        fresh
                            && self.triggers.every_turns > 0
                            && turn.is_multiple_of(self.triggers.every_turns)
                    };
                    self.start(session, compile);
                    self.arm_idle(session);
                }
                HookEvent::Checkpoint { session, .. } if self.triggers.at_checkpoint => {
                    // Mid-turn: the scribe only, over ended turns, no summary of the turn still running.
                    let (inner, sid, budget) = (self.inner.clone(), session.clone(), self.budget);
                    self.track(session, async move { inner.compile_memory(&sid, Instant::now() + budget, true).await });
                }
                HookEvent::PreCompact { session, .. } => {
                    let deadline = Instant::now() + self.budget;
                    self.inner.run_pending(session).await;
                    if self.triggers.before_compaction {
                        self.inner.compile_memory(session, deadline, false).await;
                    }
                }
                HookEvent::SessionEnd { session } => {
                    self.cancel_idle(session);
                    self.wait_tasks(Some(session)).await;
                    if self.triggers.session_end {
                        // One budget for the pending summaries and the scribe together.
                        let deadline = Instant::now() + self.budget;
                        let _ = tokio::time::timeout_at(deadline, self.inner.run_pending(session)).await;
                        self.inner.compile_memory(session, deadline, false).await;
                    }
                    self.inner
                        .sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&session.0);
                }
                _ => {}
            }
            HookReply::default()
        })
    }
}

impl Inner {
    /// Runs the scribe in its own task, which outlives a dropped caller; waits until `deadline`.
    async fn compile_memory(self: &Arc<Self>, session: &SessionId, deadline: Instant, ended_only: bool) {
        let (inner, session) = (self.clone(), session.clone());
        let task = tokio::spawn(async move { inner.compile_locked(&session, deadline, ended_only).await });
        let _ = tokio::time::timeout_at(deadline, task).await;
    }

    /// Runs the scribe for every session with prompts left unwritten, oldest first.
    async fn recover(&self, current: &SessionId, resumed: bool, deadline: Instant) {
        // A new session's own prompts are not left over.
        let (db, skip) = (self.db.clone(), (!resumed).then(|| current.0.clone()));
        let left = tokio::task::spawn_blocking(move || unwritten_sessions(&db, skip.as_deref()))
            .await
            .unwrap_or_default();
        for session in left {
            if !self.compile_locked(&SessionId(session), deadline, false).await {
                break;
            }
        }
    }

    // [SOT:mem:scribe-run] Scribe runs over the prompts after the mark; false when some stay unwritten.
    async fn compile_locked(&self, session: &SessionId, deadline: Instant, ended_only: bool) -> bool {
        let _guard = self.compiling.lock().await;
        let root = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session.0)
            .map(|s| s.root.clone())
            .unwrap_or_default();
        let root = if root.as_os_str().is_empty() {
            self.root.lock().unwrap_or_else(|p| p.into_inner()).clone()
        } else {
            root
        };
        // no root at all defers: a rootless store would drop every path citation
        if root.as_os_str().is_empty() {
            return false;
        }
        let store = MemoryStore::new(self.db.clone()).with_root(root);
        while Instant::now() < deadline {
            match self.scribe_span(&store, session, deadline, ended_only).await {
                Some(true) => {}
                Some(false) => return true,
                None => return false,
            }
        }
        false
    }

    /// The next span of `session` (only its ended turns when `ended_only`) and the mark of the last run.
    fn next_span(&self, store: &MemoryStore, session: &SessionId, ended_only: bool) -> super::Result<(ScribeSpan, RunMark)> {
        let previous = store.last_run()?;
        // The session's own mark wins: the last run may have been another session's.
        let mark = RunMark {
            through_decision: session_mark(&self.db, &session.0).or_else(|| previous.through_decision.clone()),
            through_summary_at: previous.through_summary_at,
        };
        let span = scribe::load_span(&self.db, session, &mark)?;
        if !ended_only {
            return Ok((span, previous));
        }
        let ended = self
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&session.0)
            .map_or(0, |s| s.last_turn);
        Ok((ended_part(span, ended), previous))
    }

    /// One scribe call: `Some(true)` when more prompts may be pending, `None` when the mark did not move.
    async fn scribe_span(&self, store: &MemoryStore, session: &SessionId, deadline: Instant, ended_only: bool) -> Option<bool> {
        let started_at = now_ms();
        let (span, previous) = match self.next_span(store, session, ended_only) {
            Ok(next) => next,
            Err(e) => {
                self.log(session, "scribe", e.to_string());
                return None;
            }
        };
        if span.prompts.is_empty() {
            return Some(false);
        }
        let models = match self.models.models().await {
            Ok(models) => models,
            Err(hint) => {
                self.defer(store, session, started_at, previous, &hint);
                return None;
            }
        };
        let tags = self.span_tags(&span).await;
        let noting = Noting {
            inner: models.as_ref(),
            notices: Mutex::new(Vec::new()),
        };
        let redactor = self.redactor.get().map(|r| &**r);
        let run = tokio::time::timeout_at(deadline, scribe::run_scribe(&noting, store, &span, &tags, redactor)).await;
        let turn = span.turns.last().copied().unwrap_or_default();
        for notice in noting.notices.into_inner().unwrap_or_else(|p| p.into_inner()) {
            let mut fact = Fact::new(FactKind::Hook);
            fact.tool = Some("memory".into());
            fact.detail = Some(serde_json::json!({"notice": notice}));
            self.facts.record(session, turn, fact);
        }
        let report = match run {
            Ok(Ok(report)) => report,
            Ok(Err(ScribeError::NoModel(hint))) => {
                self.defer(store, session, started_at, previous, &hint);
                return None;
            }
            Ok(Err(e)) => {
                self.log(session, "scribe", e.to_string());
                return None;
            }
            // The budget ran out: the span stays for the next trigger.
            Err(_) => return None,
        };
        let record = RunRecord {
            started_at,
            mark: RunMark {
                through_decision: span.last_decision.clone(),
                through_summary_at: previous.through_summary_at,
            },
            created: report.created,
            merged: report.duplicates,
            superseded: report.superseded,
            report: format!(
                "scribe: {} created, {} duplicates, {} superseded, {} rejected, {} unverified",
                report.created, report.duplicates, report.superseded, report.rejected, report.unverified
            ),
        };
        if let Err(e) = store.record_run(&record) {
            self.log(session, "scribe", e.to_string());
            return None;
        }
        Some(span.prompts.len() >= SPAN_PROMPTS)
    }

    /// Records a run that wrote nothing because no model is set; the mark stays.
    fn defer(&self, store: &MemoryStore, session: &SessionId, started_at: i64, mark: RunMark, hint: &str) {
        let record = RunRecord {
            started_at,
            mark,
            report: format!("scribe deferred: {hint}"),
            ..Default::default()
        };
        if let Err(e) = store.record_run(&record) {
            self.log(session, "scribe", e.to_string());
        }
    }

    /// Tags of a span: the path rules, else the prompts' text.
    async fn span_tags(&self, span: &ScribeSpan) -> Vec<String> {
        let Some(sot) = &self.sot else { return Vec::new() };
        let (vocab, asker, paths) = (sot.snapshot(), self.asker.get().cloned(), span.paths.clone());
        let text = span.prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>().join("\n");
        tokio::task::spawn_blocking(move || tagging::tags_for_span(asker.as_deref(), &vocab, &paths, &text))
            .await
            .unwrap_or_default()
    }

    async fn run_pending(&self, session: &SessionId) {
        let _guard = self.summaries.lock().await;
        let turns = {
            let (db, key) = (self.db.clone(), session.0.clone());
            tokio::task::spawn_blocking(move || pending_turns(&db, &key))
                .await
                .unwrap_or_default()
        };
        for turn in turns {
            self.compile_turn(session, turn).await;
        }
    }

    async fn compile_turn(&self, session: &SessionId, turn: u32) {
        let loaded = {
            let (db, facts, session) = (self.db.clone(), self.facts.clone(), session.clone());
            tokio::task::spawn_blocking(move || tool_facts(&db, &facts, &session, turn)).await
        };
        let Ok(Some(tool_facts)) = loaded else { return };
        let (status, summary) = mechanical_summary(&tool_facts);
        let tags = self.tags_for(&tool_facts);
        if !tags.is_empty() {
            self.tag_decision(session, turn, &tags).await;
        }
        let summary = TurnSummary {
            session: session.clone(),
            turn,
            status,
            summary,
            sot_tags: tags,
            model: None,
        };
        let facts = self.facts.clone();
        let written = tokio::task::spawn_blocking(move || {
            // A summary another run wrote meanwhile stays.
            match facts.summary(&summary.session, summary.turn) {
                Ok(None) => facts.put_summary(&summary),
                other => other.map(|_| ()),
            }
        })
        .await;
        if let Ok(Err(e)) = written {
            self.log(session, "summary", format!("turn summary not written: {e}"));
        }
    }

    /// Writes the turn's tags onto its decision row, where `/memory search sot:KEY` looks.
    async fn tag_decision(&self, session: &SessionId, turn: u32, tags: &[String]) {
        let (db, key) = (self.db.clone(), session.0.clone());
        let json = serde_json::to_string(tags).unwrap_or_else(|_| "[]".into());
        let done = tokio::task::spawn_blocking(move || {
            db.write(move |tx| {
                tx.execute("UPDATE decisions SET sot_tags = ?1 WHERE session_id = ?2 AND turn = ?3", (json, key, turn))?;
                Ok(())
            })
        })
        .await;
        if let Ok(Err(e)) = done {
            self.log(session, "summary", format!("decision tags not written: {e}"));
        }
    }

    /// Tags from the path rules over the turn's paths; the model never picks them.
    fn tags_for(&self, facts: &[Fact]) -> Vec<String> {
        let Some(sot) = &self.sot else { return Vec::new() };
        let vocab = sot.snapshot();
        let mut tags: Vec<String> = facts
            .iter()
            .flat_map(|f| f.paths.iter())
            .flat_map(|p| vocab.tags_for_path(p))
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }

    fn log(&self, session: &SessionId, code: &str, message: String) {
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(session.0.clone()),
            kind: "internal".into(),
            code: Some(format!("memory_{code}")),
            message,
            context: None,
            created_at: now_ms(),
        };
        self.db.submit(move |tx| rows::insert_error(tx, &row));
    }
}

/// The session's turns with a prompt and no summary, in order.
/// `span` cut before the first prompt of a turn above `ended`; its facts and mark follow the kept prompts.
fn ended_part(mut span: ScribeSpan, ended: u32) -> ScribeSpan {
    let top = span.prompts.iter().map(|p| p.turn).max().unwrap_or(0);
    if top <= ended {
        return span;
    }
    // turns run one at a time, so all below the highest pending one have ended, seen here or not
    let upto = ended.max(top - 1);
    let keep = span.prompts.iter().take_while(|p| p.turn <= upto).count();
    span.prompts.truncate(keep);
    span.turns = span.prompts.iter().map(|p| p.turn).collect();
    span.turns.dedup();
    let turns = span.turns.clone();
    span.facts.retain(|line| {
        line.split(' ').next().and_then(|t| t.parse::<u32>().ok()).is_some_and(|t| turns.contains(&t))
    });
    span.last_decision = span.prompts.last().map(|p| p.decision_id.clone());
    span
}

fn pending_turns(db: &Db, session: &str) -> Vec<u32> {
    let _ = db.flush();
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT DISTINCT m.turn FROM messages m
             WHERE m.session_id = ?1 AND m.role = 'user'
               AND NOT EXISTS (SELECT 1 FROM turn_summaries s WHERE s.session_id = m.session_id AND s.turn = m.turn)
             ORDER BY m.turn",
        )?;
        let turns = stmt.query_map([session], |r| r.get::<_, u32>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(turns)
    })
    .unwrap_or_default()
}

fn tool_facts(db: &Db, facts: &Facts, session: &SessionId, turn: u32) -> Option<Vec<Fact>> {
    let _ = db.flush();
    let stored = facts.for_turn(session, turn).ok()?;
    Some(stored.into_iter().map(|s| s.fact).filter(|f| f.kind == FactKind::Tool).collect())
}

/// The furthest decision a run of `session` reached, if any did.
fn session_mark(db: &Db, session: &str) -> Option<String> {
    let _ = db.flush();
    db.read(|c| {
        Ok(c.query_row(
            "SELECT d.id FROM compile_runs r JOIN decisions d ON d.id = r.through_decision
             WHERE d.session_id = ?1 AND r.finished_at IS NOT NULL ORDER BY d.created_at DESC, d.id DESC LIMIT 1",
            [session],
            |r| r.get::<_, String>(0),
        )
        .ok())
    })
    .ok()
    .flatten()
}

/// Sessions with a prompt after their own mark, or after the furthest mark for one never written; oldest first.
fn unwritten_sessions(db: &Db, skip: Option<&str>) -> Vec<String> {
    let _ = db.flush();
    let sessions: Vec<String> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT s.session_id FROM
                   (SELECT session_id, MIN(created_at) AS first, MAX(created_at) AS last FROM decisions
                    WHERE session_id IS NOT NULL GROUP BY session_id) s
                 WHERE s.last > COALESCE(
                   (SELECT MAX(d.created_at) FROM compile_runs r JOIN decisions d ON d.id = r.through_decision
                    WHERE d.session_id = s.session_id),
                   (SELECT MAX(d.created_at) FROM compile_runs r JOIN decisions d ON d.id = r.through_decision),
                   -1)
                 ORDER BY s.first",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    sessions.into_iter().filter(|s| skip != Some(s.as_str())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(tool: &str, error: Option<&str>) -> Fact {
        let mut f = Fact::new(FactKind::Tool);
        f.tool = Some(tool.into());
        f.error = error.map(str::to_string);
        f
    }

    #[test]
    fn mechanical_counts_tools_and_reports_the_first_error() {
        let facts = [fact("read", None), fact("edit", Some("boom\nline two")), fact("read", None), fact("read", Some("later"))];
        let (status, text) = mechanical_summary(&facts);
        assert_eq!(status, "FAILURE");
        assert_eq!(text, "tools: read 3, edit 1; error: boom line two");
        let (status, text) = mechanical_summary(&[fact("shell", None)]);
        assert_eq!((status.as_str(), text.as_str()), ("INFO", "tools: shell 1"));
        assert_eq!(mechanical_summary(&[]).1, "tools: none");
    }

    #[test]
    fn mechanical_summary_is_cut_at_200_characters() {
        let long = "e".repeat(500);
        let (_, text) = mechanical_summary(&[fact("shell", Some(&long))]);
        assert_eq!(text.chars().count(), 200);
    }
}
