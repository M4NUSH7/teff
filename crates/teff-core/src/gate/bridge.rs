use super::basediff::{BaseDiff, Diff};
use super::{DecisionSink, affected, evidence, runner, store};
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::engine::Turn;
use crate::facts::{Fact, FactKind, codec};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::{AgentId, CallId, Event, GateVerdict, SessionId, ToolStatus};
use crate::security::{ProcessSpawn, SecurityConfig, scan_changed};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::CardBuilder;
use teff_gate::evidence::{MemoryRef, ReviewEvidence};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateConfig, GateResult};
use teff_gate::protocol::{Decoded, Kind, Question};
use teff_store::Db;

pub trait MemorySource: Send + Sync {
    fn candidates(&self, text: &str, n: usize) -> Vec<MemoryRef>;
    fn failures(&self, paths: &[String]) -> Vec<String>;
}
pub trait LeaseCheck: Send + Sync {
    fn holds(&self, agent: Option<&AgentId>, rel: &str) -> bool;
}
struct OwnLease;
impl LeaseCheck for OwnLease {
    fn holds(&self, _agent: Option<&AgentId>, _rel: &str) -> bool {
        true
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Success,
    Failure,
    Partial,
    Aborted,
}
#[derive(Clone)]
pub struct GateBridge {
    pub(super) asker: Arc<Asker>,
    pub(super) db: Arc<Db>,
    pub(super) index: Option<Arc<crate::index::CodeIndex>>,
    pub(super) sot: Option<Arc<crate::sot::SotState>>,
    pub(super) settings: Arc<crate::config::Settings>,
    pub(super) root: PathBuf,
    folder: PathBuf,
    pub(super) memory: Arc<RwLock<Arc<dyn MemorySource>>>,
    pub(super) lease: Arc<RwLock<Arc<dyn LeaseCheck>>>,
    pub(super) pending: Arc<Mutex<HashMap<CallId, super::action::Pending>>>,
    pub(super) plans: Arc<Mutex<HashMap<String, Vec<TaskPlan>>>>,
    last: Arc<Mutex<Option<GateResult>>>,
    session: Arc<Mutex<Option<String>>>,
    planned: Arc<Mutex<Option<String>>>,
    no_checks: Arc<Mutex<HashSet<String>>>,
    basediff: Arc<BaseDiff>,
    sink: Arc<DecisionSink>,
    facts: Arc<crate::facts::Facts>,
}
impl GateBridge {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        asker: Arc<Asker>,
        db: Arc<Db>,
        index: Option<Arc<crate::index::CodeIndex>>,
        sot: Option<Arc<crate::sot::SotState>>,
        settings: Arc<crate::config::Settings>,
        root: PathBuf,
        folder: PathBuf,
        sink: Arc<DecisionSink>,
        facts: Arc<crate::facts::Facts>,
    ) -> Self {
        Self {
            asker,
            memory: Arc::new(RwLock::new(Arc::new(evidence::Decisions(db.clone())))),
            db,
            index,
            sot,
            settings,
            root,
            folder,
            sink,
            lease: Arc::new(RwLock::new(Arc::new(OwnLease))),
            pending: Default::default(),
            plans: Default::default(),
            last: Default::default(),
            session: Default::default(),
            planned: Default::default(),
            no_checks: Default::default(),
            basediff: Default::default(),
            facts,
        }
    }
    /// Records the task base (`HEAD` and the files already dirty) for the planning session, the one the review looks up.
    pub async fn begin_task(&self, task: &str) {
        let planned = self.planned.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let session = planned.or_else(|| self.session.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap_or_default();
        self.basediff.begin(&self.root, &session, task).await;
    }
    pub fn asker(&self) -> &Arc<Asker> {
        &self.asker
    }
    pub(crate) async fn show_warnings(&self, events: tokio::sync::mpsc::Sender<Event>) {
        self.sink.set_events(events);
        self.sink.show_warnings().await;
    }
    pub fn set_memory(&self, m: Arc<dyn MemorySource>) {
        *self.memory.write().unwrap_or_else(|p| p.into_inner()) = m;
    }
    pub fn set_lease(&self, l: Arc<dyn LeaseCheck>) {
        *self.lease.write().unwrap_or_else(|p| p.into_inner()) = l;
    }
    pub fn last(&self) -> Option<GateResult> {
        self.last.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    pub(super) fn remember(&self, r: GateResult) {
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(r);
    }
    fn record_fact(&self, session: &SessionId, turn: u32, f: Fact) {
        self.facts.record(session, turn, f);
    }
    pub fn set_outcome(&self, task: &str, outcome: Outcome, notes: Option<&str>) {
        store::outcome(
            &self.db,
            task,
            self.session
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            outcome,
            notes,
        );
    }
    fn cfg(&self) -> GateConfig {
        let c = &self.settings.workflow.gate;
        GateConfig {
            pass: c.pass as f32,
            fill: c.fill as f32,
            max_fill_rounds: c.max_fill_rounds,
            max_replans: c.max_replans,
        }
    }
    pub async fn plan(&self, t: &Turn<'_>, request: &str, plan: &Plan, at: Attempt) -> GateResult {
        self.bind(t.session());
        let started = Instant::now();
        let (this, request, plan) = (self.clone(), request.to_string(), plan.clone());
        let cfg = self.cfg();
        let (mut result, ev, answers) = tokio::task::spawn_blocking(move || {
            let ev = this.evidence(&request, &plan);
            let (r, answers) = store::capture(|| teff_gate::plan_gate(&ev, &cfg, at, &this.asker));
            (r, ev, answers)
        })
        .await
        .expect("gate evidence worker panicked");
        for lockfile in [
            "Cargo.lock",
            "package-lock.json",
            "pnpm-lock.yaml",
            "poetry.lock",
            "uv.lock",
            "go.sum",
        ] {
            if self.root.join(lockfile).is_file() {
                result.evidence_refs.push(lockfile.into());
            }
        }
        result.evidence_refs.sort();
        result.evidence_refs.dedup();
        self.note_once(t.session(), &mut result);
        self.basediff.reset(&t.session().0);
        *self.planned.lock().unwrap_or_else(|p| p.into_inner()) = Some(t.session().0.clone());
        self.plans
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(t.session().0.clone(), ev.plan.tasks.clone());
        let task = if ev.plan.tasks.len() == 1 {
            Some(ev.plan.tasks[0].id.as_str())
        } else {
            None
        };
        store::record(
            &self.db,
            store::Decision {
                session: &t.session().0,
                turn: t.number(),
                task,
                at,
                result: &result,
                evidence: json!(ev),
                latency: started.elapsed().as_millis() as u64,
            },
            answers,
        );
        self.publish(t, &result).await;
        result
    }
    pub async fn review(&self, t: &Turn<'_>, task: &TaskPlan, at: Attempt) -> GateResult {
        self.bind(t.session());
        let started = Instant::now();
        let checks = &self.settings.workflow.checks;
        // In worktree mode the unit's changes live in its worktree: every check and file read of the review runs there.
        let work = crate::tool::unit_root_for(t.session(), &task.write_set).unwrap_or_else(|| self.root.clone());
        let typecheck = if let Some(c) = &checks.typecheck {
            Some(runner::run(c, &work, t.io()).await)
        } else {
            None
        };
        let mut verification = Vec::new();
        for c in &task.verification {
            verification.push(runner::run(c, &work, t.io()).await);
        }
        let lint = if let Some(c) = &checks.lint {
            Some(runner::run(c, &work, t.io()).await)
        } else {
            None
        };
        let mut counts: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        for stored in t
            .facts()
            .for_turn(t.session(), t.number())
            .unwrap_or_default()
        {
            let Some(detail) = stored.fact.detail else {
                continue;
            };
            if let Some(touch) = detail.get("gate_touched") {
                if touch
                    .get("task")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id != task.id)
                {
                    continue;
                }
                for path in &stored.fact.paths {
                    let count = counts.entry(path.clone()).or_default();
                    count.0 += touch["added"].as_u64().unwrap_or(0);
                    count.1 += touch["removed"].as_u64().unwrap_or(0);
                }
            }
        }
        let mut changed: Vec<String> = counts.keys().cloned().collect();
        if !task.commands.is_empty() {
            // A declared command can change its write-set files without a recorded touch.
            for entry in &task.write_set {
                if !changed.contains(entry) && work.join(entry).is_file() {
                    changed.push(entry.clone());
                }
            }
        }
        let summary = counts
            .iter()
            .map(|(path, (added, removed))| format!("{path} +{added} -{removed}\n"))
            .collect::<String>();
        let mut sot = Vec::new();
        if let Some(state) = &self.sot {
            let vocab = state.snapshot();
            for path in &changed {
                sot.extend(vocab.tags_for_path(path));
                sot.extend(state.file_tags(&work.join(path)));
            }
            sot.sort();
            sot.dedup();
        }
        let (mut security, mut security_notes) = (Vec::new(), Vec::new());
        if checks.security.enabled {
            let home = self.folder.parent().and_then(|p| p.parent()).map(PathBuf::from);
            let trusted = !matches!(self.settings.trust, crate::config::TrustState::NeedsApproval { .. });
            let cfg = SecurityConfig::from_checks(checks, home, trusted);
            let (root, files) = (work.clone(), changed.clone());
            let scan = tokio::task::spawn_blocking(move || scan_changed(&root, &files, &cfg, &ProcessSpawn)).await;
            match scan {
                Ok(report) => (security, security_notes) = (report.gate_findings(), report.notes()),
                Err(_) => security_notes.push("security: scan did not finish".into()),
            }
        }
        // The index covers the project root; a unit worktree is another tree, so its name checks are skipped.
        let index = self.index.clone().filter(|_| work == self.root);
        let (root, files) = (work.clone(), changed.clone());
        let scan = tokio::task::spawn_blocking(move || crate::quality::scan_changed(&root, &files, index.as_deref(), &|rel| crate::quality::head_source(&root, rel))).await;
        let (quality, quality_notes) = match scan {
            Ok(report) => (report.findings, report.notes),
            Err(_) => (Vec::new(), vec!["quality: scan did not finish".to_string()]),
        };
        let session = t.session().0.clone();
        let (last, waved) = {
            let plans = self.plans.lock().unwrap_or_else(|p| p.into_inner());
            let waves = &self.settings.workflow.waves;
            let planned = plans.get(&session);
            // A wave plan runs its tests in the wave gate, not after the last task.
            (planned.and_then(|p| p.last()).is_some_and(|l| l.id == task.id), waves.enabled && planned.is_some_and(|p| p.len() >= waves.min_tasks as usize))
        };
        let mut diff_notes = Vec::new();
        if last && !waved && checks.test_at_end != "off" && let Some(test) = &checks.test {
            // [SOT:gate:tests] the plan's test run joins the verification, so a failure fails the review
            let files = self.basediff.plan_files(&session, &changed);
            let scope = checks.test_at_end != "full";
            let root = work.clone();
            let found = tokio::task::spawn_blocking(move || affected::affected_packages(&root, &files)).await.unwrap_or_default();
            let command = affected::scoped_test_command(test, &found, scope);
            let mut run = runner::run(&command, &work, t.io()).await;
            if !run.ok && !run.tail.is_empty() {
                let first = run.first_error.take().unwrap_or_else(|| runner::NO_DETAIL.into());
                run.first_error = Some(format!("{first}\n{}", run.tail));
            }
            verification.push(run);
        }
        let review = &self.settings.workflow.review;
        if review.diff_check != "off" {
            let dirs = if task.commands.is_empty() { Vec::new() } else { task.write_set.clone() };
            let known = self.basediff.plan_files(&session, &changed);
            match self.basediff.check(&self.root, &session, &task.id, &known, &dirs, &review.diff_ignore).await {
                Diff::Unexplained(files) => {
                    let text = format!("files changed without a recorded edit: {}", files.join(", "));
                    if review.diff_check == "block" {
                        verification.push(teff_gate::evidence::CheckRun { command: "diff check".into(), ok: false, first_error: Some(text), tail: String::new() });
                    } else {
                        diff_notes.push(format!("diff: {text}"));
                    }
                }
                Diff::NotGit => diff_notes.push("diff: not a git repository; the diff check is skipped".into()),
                Diff::Clean | Diff::Skipped => {}
            }
        }
        self.basediff.explained(&session, &changed);
        let ev = ReviewEvidence {
            task: task.clone(),
            typecheck,
            verification,
            lint,
            changed,
            diff_summary: summary.chars().take(600).collect(),
            sot,
            security,
            security_notes,
            quality,
            quality_notes,
        };
        let (ask, cfg, copy) = (self.asker.clone(), self.cfg(), ev.clone());
        let (mut result, answers) = tokio::task::spawn_blocking(move || {
            store::capture(|| teff_gate::review_gate(&copy, &cfg, at, &ask))
        })
        .await
        .expect("gate review worker panicked");
        result.notes.extend(diff_notes);
        self.note_once(t.session(), &mut result);
        store::record(
            &self.db,
            store::Decision {
                session: &t.session().0,
                turn: t.number(),
                task: Some(&task.id),
                at,
                result: &result,
                evidence: json!(ev),
                latency: started.elapsed().as_millis() as u64,
            },
            answers,
        );
        self.publish(t, &result).await;
        result
    }
    /// Whether the review gate lets the task on: a yes passes whatever its weight (ADR 0020).
    pub fn review_passes(result: &GateResult) -> bool {
        result.verdict == teff_gate::GateVerdict::Yes
    }
    /// Below `fill`, a passing review shows the gate's doubts (`items`) as one warning for the task.
    pub async fn advise_doubts(t: &Turn<'_>, result: &GateResult, id: &str, items: &[String]) {
        let fill = t.settings().workflow.gate.fill as f32;
        if Self::review_passes(result) && result.weight < fill {
            let text = if items.is_empty() {
                format!("the gate has doubts about task {id}; continuing (score {:.2})", result.weight)
            } else {
                format!("the gate has doubts about task {id}; continuing\n{}", items.join("\n"))
            };
            t.io().emit(Event::Text { kind: crate::protocol::TextKind::Finding, text, done: true }).await;
        }
    }
    pub(super) fn bind(&self, session: &SessionId) {
        let mut current = self.session.lock().unwrap_or_else(|p| p.into_inner());
        if current.as_deref() != Some(&session.0) {
            self.asker.reset_warnings();
            *current = Some(session.0.clone());
        }
        self.sink.session(&session.0);
    }
    fn note_once(&self, session: &SessionId, r: &mut GateResult) {
        if r.notes.iter().any(|n| n == teff_gate::checks::NO_CHECKS)
            && !self
                .no_checks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(session.0.clone())
        {
            r.notes.retain(|n| n != teff_gate::checks::NO_CHECKS);
        }
    }
    async fn publish(&self, t: &Turn<'_>, r: &GateResult) {
        self.sink.show_warnings().await;
        *self.last.lock().unwrap_or_else(|p| p.into_inner()) = Some(r.clone());
        let (missing, conflicts) = strings(r);
        let verdict = verdict(r);
        t.hooks()
            .fire(&HookEvent::GateResult {
                session: t.session().clone(),
                turn: t.number(),
                stage: store::label(&r.phase),
                verdict,
                weight: r.weight,
                missing: missing.clone(),
                conflicts: conflicts.clone(),
            })
            .await;
        t.io()
            .emit(Event::Gate {
                verdict,
                weight: r.weight,
                missing,
                conflicts,
            })
            .await;
    }
    async fn narration(&self, session: &SessionId, turn: u32) -> usize {
        let (db, ask, session, folder) = (
            self.db.clone(),
            self.asker.clone(),
            session.0.clone(),
            self.folder.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let _ = db.flush();
            let blocks = narration_blocks(&db, &session, turn);
            let mut chars = 0;
            for text in blocks
                .iter()
                .filter_map(|b| super::codec::from_blocks(codec::from_blocks, b, &folder).ok())
                .filter(|p| {
                    p.iter()
                        .any(|p| matches!(p, teff_provider::Part::ToolCall { .. }))
                })
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| {
                            if let teff_provider::Part::Text(s) = p {
                                Some(s.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|s| !s.is_empty())
                .take(3)
            {
                let mut card = CardBuilder::new(ask.counter(), 800);
                card.field("text", &text, 1);
                let q = Question {
                    kind: Kind::Choice,
                    text: "Is this text narration or a finding?".into(),
                    options: vec!["narration".into(), "finding".into()],
                };
                if ask.ask(Use::Narration, &card.build(), &[q])[0].decoded == Decoded::Choice(0) {
                    chars += text.chars().count();
                }
            }
            chars
        })
        .await
        .unwrap_or(0)
    }
}
fn narration_blocks(db: &Db, session: &str, turn: u32) -> Vec<String> {
    db.read(|c| {
        let mut query = c.prepare(
            "SELECT blocks FROM messages WHERE session_id=?1 AND turn=?2
            AND role='assistant' AND blocks IS NOT NULL ORDER BY seq",
        )?;
        Ok(query
            .query_map((session, turn), |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap_or_default()
}
pub(super) fn verdict(r: &GateResult) -> GateVerdict {
    if r.verdict == teff_gate::GateVerdict::Yes {
        GateVerdict::Yes
    } else {
        GateVerdict::No
    }
}
pub(super) fn strings(r: &GateResult) -> (Vec<String>, Vec<String>) {
    (
        r.missing
            .iter()
            .map(|m| format!("{}: {}", m.check, m.detail))
            .collect(),
        r.conflicts
            .iter()
            .map(|c| {
                format!(
                    "{} ({}): {}",
                    c.memory_id,
                    store::label(&c.severity),
                    c.summary
                )
            })
            .collect(),
    )
}
impl TurnPart for GateBridge {
    fn section(&self) -> DynamicSection {
        DynamicSection::Gate
    }
    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if t.role != crate::protocol::Role::Orchestrator {
                return None;
            }
            self.last().map(|r| r.to_prompt_json())
        })
    }
}
impl Hook for GateBridge {
    fn name(&self) -> &str {
        "gate"
    }
    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(
            kind,
            HookKind::SessionStart | HookKind::UserPrompt | HookKind::TurnEnd | HookKind::PostTool
        )
    }
    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            self.bind(ev.session());
            match ev {
                HookEvent::PostTool {
                    session,
                    turn,
                    call,
                    status,
                    touched,
                    ..
                } => {
                    let pending = self
                        .pending
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(call);
                    if *status == ToolStatus::Ok
                        && let Some(pending) = pending
                    {
                        let mut f = Fact::new(FactKind::Hook);
                        f.tool = Some("gate".into());
                        f.call = Some(call.clone());
                        f.paths = touched.clone();
                        f.detail = Some(
                            json!({"gate_touched":{"task":pending.task,"added":pending.added,"removed":pending.removed}}),
                        );
                        self.record_fact(session, *turn, f);
                    }
                }
                HookEvent::TurnEnd { session, turn } => {
                    self.pending
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .retain(|_, p| p.session != session.0);
                    let chars = self.narration(session, *turn).await;
                    let mut f = Fact::new(FactKind::Hook);
                    f.tool = Some("gate".into());
                    f.detail = Some(json!({"narration_judge":chars}));
                    self.record_fact(session, *turn, f);
                }
                _ => {}
            }
            if !matches!(ev, HookEvent::SessionStart { .. }) {
                self.sink.show_warnings().await;
            }
            HookReply::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narration_query_reads_only_the_turns_assistant_blocks() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("narration.db")).unwrap();
        db.submit(|tx| {
            for session in ["current", "other"] {
                tx.execute(
                    "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
                    VALUES (?1,'orchestrator','auto','efficient',0,0)",
                    [session],
                )?;
                for turn in 1..=100 {
                    for (seq, role) in ["user", "assistant", "tool"].iter().enumerate() {
                        let text = format!("{session}-{turn}-{role}");
                        tx.execute(
                            "INSERT INTO messages (id,session_id,turn,seq,role,blocks,created_at)
                            VALUES (?1,?2,?3,?4,?5,?1,0)",
                            rusqlite::params![text, session, turn, seq as i64, role],
                        )?;
                    }
                }
            }
            Ok(())
        });
        db.flush().unwrap();
        assert_eq!(
            narration_blocks(&db, "current", 73),
            ["current-73-assistant"]
        );
        assert!(narration_blocks(&db, "current", 101).is_empty());
    }
}
