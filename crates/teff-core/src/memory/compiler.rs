//! The turn compiler: after each turn, the utility model writes the three-field summary
//! (`status`, `summary`, tags from path rules) into `turn_summaries`, off the turn's path.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Deserialize;
use teff_gate::ask::Asker;
use teff_store::{Db, new_id, now_ms, rows};
use tokio::task::JoinHandle;

use super::{CompileError, Compiler, MAX_CONTENT, MemoryStore, ModelsCell, RunRecord};
use crate::config::CompileConfig;
use crate::facts::{Fact, FactKind, Facts, TurnSummary};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::{Role, SessionId};
use crate::sot::SotState;
use crate::tokens;
use crate::utility::{self, Recorder, UtilityError};

const SYSTEM: &str = "You summarise one turn of a coding agent for a project log. Answer with only a JSON \
object {\"status\": \"INFO|SUCCESS|FAILURE|PARTIAL\", \"summary\": \"<=200 chars\"} and nothing else. \
SUCCESS: the request was done. FAILURE: it failed, or a tool error was left unresolved. PARTIAL: only part \
was done. INFO: the turn only answered or discussed. The summary says what was attempted and how it ended, \
in at most 200 characters, on one line.";

const STATUSES: [&str; 4] = ["INFO", "SUCCESS", "FAILURE", "PARTIAL"];
/// Tokens of the prompt and of the final text the model sees.
const TEXT_TOKENS: usize = 1000;
/// Tool facts listed to the model.
const MAX_FACT_LINES: usize = 40;
const MAX_OUTPUT: u32 = 256;
/// How long a session end waits for summaries still being written.
const SETTLE: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
struct Reply {
    status: String,
    summary: String,
}

fn validate(r: &Reply) -> Result<(), String> {
    if !STATUSES.contains(&r.status.as_str()) {
        return Err(format!("status `{}` is not one of INFO, SUCCESS, FAILURE, PARTIAL", r.status));
    }
    let n = r.summary.chars().count();
    if r.summary.trim().is_empty() {
        Err("the summary is empty".into())
    } else if n > MAX_CONTENT {
        Err(format!("the summary has {n} characters; the limit is {MAX_CONTENT}"))
    } else {
        Ok(())
    }
}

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

struct Turn {
    prompt: String,
    final_text: String,
    facts: Vec<Fact>,
}

struct Inner {
    db: Arc<Db>,
    facts: Arc<Facts>,
    models: Arc<ModelsCell>,
    sot: Option<Arc<SotState>>,
    warned: Mutex<HashSet<String>>,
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
    project: String,
    root: PathBuf,
    last_turn: u32,
    idle: Option<JoinHandle<()>>,
}

/// Summarises turns in the background and compiles durable memory at configured triggers.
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
                warned: Mutex::new(HashSet::new()),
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
    pub fn with_asker(self, _asker: Arc<Asker>) -> Self {
        unimplemented!("47-04b: with_asker")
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
        let deadline = tokio::time::Instant::now() + self.budget;
        for mut task in tasks {
            let _ = tokio::time::timeout_at(deadline, &mut task).await;
        }
    }

    fn start(&self, session: &SessionId, compile: bool) {
        let (inner, owner, budget) = (self.inner.clone(), session.clone(), self.budget);
        let session = session.clone();
        let task = tokio::spawn(async move {
            inner.run_pending(&session).await;
            if compile {
                inner.compile_memory(&session, tokio::time::Instant::now() + budget).await;
            }
        });
        let mut tasks = self.inner.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.retain(|(_, t)| !t.is_finished());
        tasks.push((owner.0, task));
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
                inner.compile_memory(&sid, tokio::time::Instant::now() + budget).await;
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
                | HookKind::PreCompact
                | HookKind::SessionEnd
        )
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::SessionStart {
                    session,
                    project,
                    root,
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
                                project: project.clone(),
                                root: PathBuf::from(root),
                                ..Default::default()
                            },
                        );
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
                HookEvent::PreCompact { session, .. } => {
                    let deadline = tokio::time::Instant::now() + self.budget;
                    self.inner.run_pending(session).await;
                    if self.triggers.before_compaction {
                        self.inner.compile_memory(session, deadline).await;
                    }
                }
                HookEvent::SessionEnd { session } => {
                    self.cancel_idle(session);
                    self.wait_tasks(Some(session)).await;
                    if self.triggers.session_end {
                        // One budget for the pending summaries and the compile together.
                        let deadline = tokio::time::Instant::now() + self.budget;
                        let _ = tokio::time::timeout_at(deadline, self.inner.run_pending(session)).await;
                        self.inner.compile_memory(session, deadline).await;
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
    /// Compiles memory for `session` and waits for it until `deadline`. The compile runs as its own
    /// task and finishes under its lock even when the wait ends or the caller is dropped; its
    /// extraction stops at the deadline.
    async fn compile_memory(self: &Arc<Self>, session: &SessionId, deadline: tokio::time::Instant) {
        let (inner, session) = (self.clone(), session.clone());
        let task = tokio::spawn(async move { inner.compile_locked(&session, deadline).await });
        let _ = tokio::time::timeout_at(deadline, task).await;
    }

    async fn compile_locked(&self, session: &SessionId, deadline: tokio::time::Instant) {
        let _guard = self.compiling.lock().await;
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        let (project, root) = {
            let sessions = self.sessions.lock().unwrap_or_else(|p| p.into_inner());
            sessions
                .get(&session.0)
                .map(|s| (s.project.clone(), s.root.clone()))
                .unwrap_or_default()
        };
        let folder = self
            .db
            .path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let root = if root.as_os_str().is_empty() {
            self.root.lock().unwrap_or_else(|p| p.into_inner()).clone()
        } else {
            root
        };
        // no root at all defers: a rootless store would drop every path citation
        if root.as_os_str().is_empty() {
            return;
        }
        let store = Arc::new(MemoryStore::new(self.db.clone()).with_root(root));
        let project = if project.is_empty() {
            "project"
        } else {
            &project
        };
        let models = match self.models.models().await {
            Ok(models) => models,
            Err(hint) => {
                if let Ok(mark) = store.last_run() {
                    let _ = store.record_run(&RunRecord {
                        started_at: now_ms(),
                        mark,
                        report: format!("compile deferred: {hint}"),
                        ..Default::default()
                    });
                }
                return;
            }
        };
        let compiler = Compiler::new(store.clone(), None, self.sot.clone()).with_budget(left);
        match compiler
            .run(models.as_ref(), Some(session), project, folder)
            .await
        {
            Ok(_) => {}
            // No utility model is a deferral, like the check above, not an error row.
            Err(CompileError::NoModel(hint)) => {
                if let Ok(mark) = store.last_run() {
                    let _ = store.record_run(&RunRecord {
                        started_at: now_ms(),
                        mark,
                        report: format!("compile deferred: {hint}"),
                        ..Default::default()
                    });
                }
            }
            Err(error) => self.log(session, "compile", error.to_string()),
        }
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
            tokio::task::spawn_blocking(move || load_turn(&db, &facts, &session, turn)).await
        };
        let Ok(Some(t)) = loaded else { return };
        let (status, summary, model) = self.summarise(session, turn, &t).await;
        let tags = self.tags_for(&t.facts);
        if !tags.is_empty() {
            self.tag_decision(session, turn, &tags).await;
        }
        let summary = TurnSummary {
            session: session.clone(),
            turn,
            status,
            summary,
            sot_tags: tags,
            model,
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

    /// The model's summary, else the mechanical one; the third value is the model used.
    async fn summarise(&self, session: &SessionId, turn: u32, t: &Turn) -> (String, String, Option<String>) {
        let mechanical = || {
            let (status, summary) = mechanical_summary(&t.facts);
            (status, summary, None)
        };
        let models = match self.models.models().await {
            Ok(m) => m,
            Err(hint) => {
                self.warn_once(session, turn, hint);
                return mechanical();
            }
        };
        let prompt = model_prompt(t);
        let rec = Recorder {
            db: &self.db,
            session,
            turn,
        };
        match utility::complete_json::<Reply>(
            models.as_ref(),
            Role::Utility,
            SYSTEM,
            &prompt,
            MAX_OUTPUT,
            validate,
            Some(rec),
        )
        .await
        {
            Ok(reply) => {
                let model = models.current(Role::Utility).map(|k| k.to_string());
                (reply.status, reply.summary.trim().to_string(), model)
            }
            Err(UtilityError::NoModel { hint, .. }) => {
                self.warn_once(session, turn, hint);
                mechanical()
            }
            Err(UtilityError::FailedOver { notices, .. }) => {
                for notice in notices {
                    let mut fact = Fact::new(FactKind::Hook);
                    fact.tool = Some("memory".into());
                    fact.detail = Some(serde_json::json!({"notice": notice}));
                    self.facts.record(session, turn, fact);
                }
                mechanical()
            }
            Err(_) => mechanical(),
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

    /// One warning per session, kept as a hook fact of the turn so no error row is raised.
    fn warn_once(&self, session: &SessionId, turn: u32, hint: String) {
        if self.warned.lock().unwrap_or_else(|p| p.into_inner()).insert(session.0.clone()) {
            let mut fact = Fact::new(FactKind::Hook);
            fact.tool = Some("memory".into());
            fact.detail = Some(serde_json::json!({"warning": format!("turn summaries are mechanical: {hint}")}));
            self.facts.record(session, turn, fact);
        }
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

fn load_turn(db: &Db, facts: &Facts, session: &SessionId, turn: u32) -> Option<Turn> {
    let _ = db.flush();
    let (prompt, final_text) = db
        .read(|c| {
            let prompt: Option<String> = c
                .query_row(
                    "SELECT input FROM decisions WHERE session_id = ?1 AND turn = ?2 ORDER BY created_at, id LIMIT 1",
                    (&session.0, turn),
                    |r| r.get(0),
                )
                .ok();
            let prompt = prompt.or_else(|| {
                c.query_row(
                    "SELECT content FROM messages WHERE session_id = ?1 AND turn = ?2 AND role = 'user'
                     AND content IS NOT NULL ORDER BY seq LIMIT 1",
                    (&session.0, turn),
                    |r| r.get(0),
                )
                .ok()
            });
            let last: Option<String> = c
                .query_row(
                    "SELECT content FROM messages WHERE session_id = ?1 AND turn = ?2 AND role = 'assistant'
                     AND content IS NOT NULL ORDER BY seq DESC LIMIT 1",
                    (&session.0, turn),
                    |r| r.get(0),
                )
                .ok();
            Ok((prompt.unwrap_or_default(), last.unwrap_or_default()))
        })
        .ok()?;
    let facts = facts
        .for_turn(session, turn)
        .ok()?
        .into_iter()
        .map(|s| s.fact)
        .filter(|f| f.kind == FactKind::Tool)
        .collect();
    Some(Turn {
        prompt,
        final_text,
        facts,
    })
}

fn model_prompt(t: &Turn) -> String {
    let mut out = format!(
        "prompt:\n{}\n\nfinal text:\n{}\n\nfacts:",
        head_tokens(&t.prompt, TEXT_TOKENS),
        head_tokens(&t.final_text, TEXT_TOKENS)
    );
    if t.facts.is_empty() {
        out.push_str("\n(no tool calls)");
    }
    for f in t.facts.iter().take(MAX_FACT_LINES) {
        out.push_str(&format!("\n- {}", f.tool.as_deref().unwrap_or("tool")));
        if !f.paths.is_empty() {
            out.push_str(&format!(" paths={}", f.paths.join(",")));
        }
        if let Some(code) = f.exit_code {
            out.push_str(&format!(" exit={code}"));
        }
        if let Some(e) = f.error.as_deref().filter(|e| !e.is_empty()) {
            let one_line = e.split_whitespace().collect::<Vec<_>>().join(" ");
            out.push_str(&format!(" error={}", one_line.chars().take(200).collect::<String>()));
        }
    }
    if t.facts.len() > MAX_FACT_LINES {
        out.push_str(&format!("\n(+{} more)", t.facts.len() - MAX_FACT_LINES));
    }
    out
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

    #[test]
    fn head_keeps_the_start_within_the_token_budget() {
        let text = "alpha beta gamma delta ".repeat(400);
        let head = head_tokens(&text, 50);
        assert!(tokens::count(&head) <= 50 && !head.is_empty());
        assert!(text.starts_with(&head));
        assert_eq!(head_tokens("short", 50), "short");
    }
}
