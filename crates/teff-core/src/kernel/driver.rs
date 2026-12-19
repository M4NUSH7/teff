//! The kernel driver: the stages of a run in the order its size gives, the state saved at every boundary.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use teff_gate::plan::Plan;
use teff_provider::{Message, Part, StopReason};

use crate::engine::{EngineError, Pipeline, Turn, fire_memory_writes};
use crate::git::Git;
use crate::hooks::HookEvent;
use crate::lifecycle::budget;
use crate::plan_gate::{Depth, PlanGate};
use crate::protocol::{Event, Role};
use crate::workflow::{WorkflowState, parse_tasks};

use super::boundary::{self, BoundaryCx, BoundaryOutcome};
use super::escalate::{self, Action, Failed};
use super::model_gate::ModelGate;
use super::resume::RESUME_PROMPT;
use super::size::{Signal, initial_size, promote};
use super::types::{
    CheckOutcome, CheckpointRecord, Finding, KernelState, Milestone, Outcome, PauseReason, Size, Stage, VerifyOutcome, WorkDone,
};
use super::{check, checkpoint, evidence, milestone, plan_file, revert, stage_effort, steer, verify};

/// The diff base of a repository with no commit.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
/// What the planner is told when its first reply held no task list.
const PLAN_NUDGE: &str = r#"call the plan tool now with {"summary": "<what changes and where, at most 200 characters>", "tasks": [{"id": "T1", "title": "<task>", "steps": ["<step>"], "write_set": ["<path>"], "verification": ["<check>"]}]}"#;

/// What one stage sees: the turn and the saved state of the run.
pub struct StageCx<'a, 'b> {
    pub t: &'a mut Turn<'b>,
    pub st: &'a mut KernelState,
}

/// The five stages; the driver is tested with fakes and run with `RealStages`.
pub trait Stages: Send + Sync {
    /// The milestones of the request.
    fn plan<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>>;
    /// Writes under the lease; `feedback` goes into the same context.
    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>>;
    fn check<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome>;
    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome>;
    /// Commits the milestone; `Err` is a refusal.
    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>>;
}

/// What a resumed run needs and the state row has no column for; `<root>/.teff/plans/<session>.run.json`.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct RunNote {
    request: String,
    /// The milestone `base` and `dirty` belong to.
    milestone: String,
    /// HEAD when the milestone began; empty outside a repository.
    base: String,
    /// Paths already changed when the milestone began.
    dirty: Vec<String>,
}

impl RunNote {
    fn path(root: &Path, session: &str) -> PathBuf {
        root.join(".teff").join("plans").join(format!("{session}.run.json"))
    }

    fn load(root: &Path, session: &str) -> RunNote {
        let text = std::fs::read_to_string(Self::path(root, session)).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    fn save(&self, root: &Path, session: &str) -> Result<(), String> {
        let path = Self::path(root, session);
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join(".teff").join("plans"))
            .and_then(|()| std::fs::write(&path, text))
            .map_err(|e| format!("write {}: {e}", path.display()))
    }

    /// The base to diff against.
    fn diff_base(&self) -> &str {
        if self.base.is_empty() { EMPTY_TREE } else { &self.base }
    }
}

/// The request of the run, for the ladder's consult when there is no plan file.
pub(super) fn run_request(root: &Path, session: &str) -> String {
    RunNote::load(root, session).request
}

fn open_git(root: &Path) -> Option<Git> {
    teff_store::project::discover(root).ok().and_then(|project| Git::open(root, &project))
}

/// HEAD and the changed paths now.
async fn snapshot(root: &Path) -> (String, Vec<String>) {
    let Some(git) = open_git(root) else {
        return (String::new(), Vec::new());
    };
    let head = git.run(&["rev-parse", "--verify", "HEAD"]).await;
    let base = head.map(|sha| sha.trim().to_string()).unwrap_or_else(|_| EMPTY_TREE.to_string());
    (base, git.dirty().await.unwrap_or_default())
}

/// Distinct paths written since the milestone began: the working tree in a repository, else the `write` calls in the context.
async fn written_since(t: &mut Turn<'_>, dirty_before: &[String]) -> usize {
    if let Some(git) = open_git(&t.shared().root) {
        let now = git.dirty().await.unwrap_or_default();
        return now.iter().filter(|p| !dirty_before.contains(*p) && !p.starts_with(".teff/")).count();
    }
    let paths: BTreeSet<&str> = t
        .agent()
        .context()
        .history()
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|part| match part {
            Part::ToolCall { name, args, .. } if name == "write" => args.get("path").and_then(|v| v.as_str()),
            _ => None,
        })
        .collect();
    paths.len()
}

/// The one milestone of a `Small` or `Medium` run.
fn single(request: &str, checks: &crate::config::Checks) -> Milestone {
    let title = request.trim().lines().next().map(str::trim).filter(|line| !line.is_empty()).unwrap_or("request").to_string();
    let mut one = Milestone { id: "m1".into(), goal: title.clone(), title, write_set: Vec::new(), commands: Vec::new(), done: false };
    one.commands = check::commands_for(Size::Medium, &one, checks);
    one
}

fn findings_text(findings: &[Finding]) -> String {
    let mut out = String::from("verify findings; fix each one:");
    for f in findings {
        out.push_str(&format!("\n- {} {}:{} {} ({})", f.severity.as_str(), f.file, f.line, f.claim, f.evidence));
    }
    out
}

/// `Large` only for a plan-needing request type at or above `plan_at`; the gate's `p` is the confidence in that type.
async fn starting_size(t: &Turn<'_>, prompt: &str) -> Size {
    let mut p_plan = None;
    if let Some(gate) = t.get::<PlanGate>() {
        gate.depth_for(t.session(), t.number(), prompt).await;
        p_plan = gate
            .decision(t.session(), t.number())
            .and_then(|decision| decision.judge)
            .filter(|answer| answer.need.is_some_and(|need| need.depth() == Depth::Steps))
            .and_then(|answer| answer.p);
    }
    initial_size(p_plan, false, t.settings().workflow.kernel.plan_at as f32)
}

/// One run of the driver; an `Err` outcome ends it.
struct Run<'r, 't, 's> {
    stages: &'r dyn Stages,
    t: &'t mut Turn<'s>,
    st: KernelState,
}

impl Run<'_, '_, '_> {
    fn save(&mut self) -> Result<(), String> {
        if let Ok(spend) = budget::family_spend(self.t.db(), self.t.session()) {
            self.st.budget_spent_usd = spend.usd;
        }
        self.st = self.st.save(self.t.db())?;
        Ok(())
    }

    async fn persist(&mut self) -> Result<(), Outcome> {
        match self.save() {
            Ok(()) => Ok(()),
            Err(why) => Err(self.pause(PauseReason::Failure, Some(why)).await),
        }
    }

    /// Marks the saved state paused and says so once.
    async fn pause(&mut self, reason: PauseReason, text: Option<String>) -> Outcome {
        match KernelState::mark_paused(self.t.db(), &self.st.session, reason) {
            Ok(saved) => self.st = saved,
            Err(_) => self.st.pause(reason),
        }
        let said = match text {
            Some(text) => format!("{}: {text}", reason.as_str()),
            None => reason.as_str().to_string(),
        };
        self.t.io().emit(Event::Paused { reason: said, until: None }).await;
        Outcome::Paused(reason)
    }

    async fn status(&self, stage: Stage, id: Option<&str>) {
        stage_effort::apply(self.t, stage);
        let target = match id {
            Some(id) => format!("{} {id}", stage.as_str()),
            None => stage.as_str().to_string(),
        };
        let event = Event::Status { role: Role::Orchestrator, task: None, verb: "kernel".into(), target, reason: None };
        self.t.io().emit(event).await;
    }

    /// The ladder's answer to a round limit: `None` keeps the pause, `Some` is what it did instead.
    async fn climb(&mut self, failed: Failed<'_>) -> Option<Action> {
        let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
        escalate::on_round_failed(&mut cx, failed).await
    }

    /// The boundary after a stage: the pause request is read before the save overwrites the row.
    async fn after(&mut self, stage: Stage) -> Result<(), Outcome> {
        let requested = steer::pause_requested(self.t.db(), self.t.settings(), self.t.session());
        self.st.stage = stage;
        self.persist().await?;
        if self.t.cancelled() {
            return Err(Outcome::Cancelled);
        }
        match requested {
            Some(reason) => Err(self.pause(reason, None).await),
            None => Ok(()),
        }
    }

    /// A stage that ended in an error: the boundary first, then a `Failure` pause.
    async fn failed(&mut self, stage: Stage, why: String) -> Outcome {
        match self.after(stage).await {
            Ok(()) => self.pause(PauseReason::Failure, Some(why)).await,
            Err(outcome) => outcome,
        }
    }

    async fn milestones(&mut self, request: &str, prompt: &str, resumed: bool) -> Result<Vec<Milestone>, Outcome> {
        if self.st.size != Size::Large {
            self.st.milestones = 1;
            return Ok(vec![single(request, &self.t.settings().workflow.checks)]);
        }
        if self.st.milestones > 0
            && let Some(path) = &self.st.plan_path
        {
            return match plan_file::read(&self.t.shared().root.join(path)) {
                Ok(list) if !list.is_empty() => Ok(list),
                Ok(_) => Err(self.pause(PauseReason::Failure, Some("the plan file has no milestone".into())).await),
                Err(why) => Err(self.pause(PauseReason::Failure, Some(why)).await),
            };
        }
        let asked = if resumed && prompt != request { format!("{request}\n\n{prompt}") } else { request.to_string() };
        self.status(Stage::Plan, None).await;
        let planned = {
            let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
            self.stages.plan(&mut cx, &asked).await
        };
        match planned {
            Ok(list) if !list.is_empty() => {
                self.st.milestones = list.len() as u32;
                // A resume reads the plan from this file, so a stage that saved none gets one here.
                if self.st.plan_path.is_none() {
                    if let Err(why) = plan_file::write(&self.t.shared().root, &self.st.session, &list) {
                        return Err(self.failed(Stage::Plan, why).await);
                    }
                    self.st.plan_path = Some(format!(".teff/plans/{}.md", self.st.session));
                }
                self.after(Stage::Plan).await?;
                Ok(list)
            }
            Ok(_) => Err(self.failed(Stage::Plan, "the plan has no milestone".into()).await),
            Err(why) => Err(self.failed(Stage::Plan, why).await),
        }
    }

    /// Puts the milestone in the context and returns the feedback of its first `work`.
    async fn begin(
        &mut self,
        note: &mut RunNote,
        all: &[Milestone],
        records: &[CheckpointRecord],
        current: &Milestone,
        resume: Option<&str>,
    ) -> Result<Option<String>, Outcome> {
        let root = self.t.shared().root.clone();
        let large = self.st.size == Size::Large;
        let begun = resume.is_some() && note.milestone == current.id;
        if !begun {
            self.st.begin_milestone(self.st.milestone);
            note.milestone = current.id.clone();
            (note.base, note.dirty) = snapshot(&root).await;
            if let Err(why) = note.save(&root, &self.st.session) {
                return Err(self.pause(PauseReason::Failure, Some(why)).await);
            }
        }
        let marker = if large { format!("## This milestone\n- id: {}\n", current.id) } else { note.request.clone() };
        let held = begun
            && self.t.agent().context().history().iter().any(|m| m.parts.iter().any(|p| matches!(p, Part::Text(s) if s.contains(&marker))));
        if !held {
            let turn = self.t.number();
            let mut started = if large {
                let mut plan = all.to_vec();
                for (index, one) in plan.iter_mut().enumerate() {
                    one.done = index < self.st.milestone as usize;
                }
                let pointers = milestone::pointers(records, all, current);
                let brief = milestone::brief(&note.request, &plan_file::render(&plan), current, &pointers, self.st.last_checkpoint.as_deref());
                milestone::start_in(self.t, &brief)
            } else {
                self.t.agent().push_message(turn, Message::user(note.request.clone())).map(|_| ()).map_err(|e| e.to_string())
            };
            // A milestone that starts on a resume still hears what the person said.
            if !begun && let Some(text) = resume {
                started = started.and_then(|()| {
                    self.t.agent().push_message(turn, Message::user(text.to_string())).map(|_| ()).map_err(|e| e.to_string())
                });
            }
            if let Err(why) = started {
                return Err(self.pause(PauseReason::Failure, Some(why)).await);
            }
        }
        // Only the first `work` of a milestone has no feedback: it records what was untracked before.
        Ok(resume.filter(|_| begun).map(str::to_string))
    }

    async fn work(&mut self, current: &Milestone, feedback: Option<&str>, dirty_before: &[String], files: &mut usize) -> Result<(), Outcome> {
        self.status(Stage::Work, Some(&current.id)).await;
        let done = {
            let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
            self.stages.work(&mut cx, current, feedback).await
        };
        let done = match done {
            Ok(done) => done,
            Err(why) => return Err(self.failed(Stage::Work, why).await),
        };
        // Not a sum over calls: a retry that rewrites the same file is not a second file.
        *files = (*files).max(done.files_written).max(written_since(self.t, dirty_before).await);
        let declared = !check::commands_for(Size::Medium, current, &self.t.settings().workflow.checks).is_empty();
        let signal = Signal { files_written: *files, declared_checks: *files > 0 && declared, plan_needed: false };
        self.st.size = promote(self.st.size, &signal);
        self.after(Stage::Work).await
    }

    /// The tail to send back to the writer, or `None` when the check passed.
    async fn check(&mut self, current: &Milestone) -> Result<Option<String>, Outcome> {
        self.status(Stage::Check, Some(&current.id)).await;
        let found = {
            let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
            self.stages.check(&mut cx, current).await
        };
        let max = self.t.settings().workflow.kernel.check_rounds;
        let found = check::rounds(&mut self.st, found, max);
        self.after(Stage::Check).await?;
        match found {
            CheckOutcome::Passed => Ok(None),
            CheckOutcome::Failed { tail } => Ok(Some(tail)),
            CheckOutcome::Pause { reason, text } => {
                let tried = if reason == PauseReason::CheckFailed { self.climb(Failed::Check(&text)).await } else { None };
                match tried {
                    None => Err(self.pause(reason, Some(text)).await),
                    Some(Action::Pause(why)) => {
                        // The answer gets every round again; saved here because `pause` reloads the row.
                        self.st.check_round = 0;
                        self.persist().await?;
                        Err(self.pause(PauseReason::Failure, Some(why)).await)
                    }
                    Some(_) => {
                        self.st.check_round = 0;
                        Ok(Some(text))
                    }
                }
            }
        }
    }

    async fn verify(&mut self, current: &Milestone) -> Result<VerifyOutcome, Outcome> {
        self.status(Stage::Verify, Some(&current.id)).await;
        let found = {
            let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
            self.stages.verify(&mut cx, current).await
        };
        self.after(Stage::Verify).await?;
        match found {
            VerifyOutcome::Pause { reason, open } => {
                let tried = if reason == PauseReason::VerifyRounds { self.climb(Failed::Verify(&open)).await } else { None };
                match tried {
                    None => Err(self.pause(reason, Some(findings_text(&open))).await),
                    Some(Action::Pause(why)) => {
                        self.st.verify_round = 0;
                        self.persist().await?;
                        Err(self.pause(PauseReason::Failure, Some(why)).await)
                    }
                    Some(_) => {
                        self.st.verify_round = 0;
                        Ok(VerifyOutcome::Findings(open))
                    }
                }
            }
            other => Ok(other),
        }
    }

    async fn checkpoint(&mut self, current: &Milestone, verdict: &VerifyOutcome) -> Result<CheckpointRecord, Outcome> {
        self.status(Stage::Checkpoint, Some(&current.id)).await;
        let made = {
            let mut cx = StageCx { t: &mut *self.t, st: &mut self.st };
            self.stages.checkpoint(&mut cx, current, verdict).await
        };
        let record = match made {
            Ok(record) => record,
            Err(why) => return Err(self.failed(Stage::Checkpoint, why).await),
        };
        // The event counts milestones from 1; the state counts from 0.
        let (session, milestone) = (self.t.session().clone(), self.st.milestone + 1);
        let event = HookEvent::Checkpoint { session: session.clone(), milestone, commit: record.commit.clone() };
        self.t.hooks().fire(&event).await;
        fire_memory_writes(self.t.shared(), &session).await;
        self.st.last_checkpoint = Some(record.commit.clone().unwrap_or_else(|| current.id.clone()));
        self.st.milestone += 1;
        self.after(Stage::Checkpoint).await?;
        if let BoundaryOutcome::Pause(reason) = at_checkpoint(self.t).await {
            return Err(self.pause(reason, None).await);
        }
        Ok(record)
    }

    async fn go(&mut self, prompt: &str, resumed: bool) -> Result<(), Outcome> {
        let root = self.t.shared().root.clone();
        let mut note = RunNote::load(&root, &self.st.session);
        if !resumed || note.request.is_empty() {
            note = RunNote { request: prompt.to_string(), ..Default::default() };
            if let Err(why) = note.save(&root, &self.st.session) {
                self.persist().await?;
                return Err(self.pause(PauseReason::Failure, Some(why)).await);
            }
        }
        self.persist().await?;
        let all = self.milestones(&note.request, prompt, resumed).await?;
        let mut resume = resumed.then_some(prompt);
        let mut files = 0;
        let mut records = Vec::new();
        while let Some(current) = all.get(self.st.milestone as usize) {
            let mut feedback = self.begin(&mut note, &all, &records, current, resume.take()).await?;
            let verdict = loop {
                self.work(current, feedback.as_deref(), &note.dirty, &mut files).await?;
                if let Some(tail) = self.check(current).await? {
                    feedback = Some(tail);
                    continue;
                }
                if self.st.size != Size::Large {
                    break VerifyOutcome::Approved { minor: Vec::new() };
                }
                match self.verify(current).await? {
                    VerifyOutcome::Findings(found) => feedback = Some(findings_text(&found)),
                    approved => break approved,
                }
            };
            escalate::on_milestone_passed(&mut StageCx { t: &mut *self.t, st: &mut self.st });
            if self.st.size == Size::Small {
                self.st.milestone += 1;
            } else {
                records.push(self.checkpoint(current, &verdict).await?);
            }
        }
        self.st.stage = Stage::Done;
        self.persist().await
    }
}

// [SOT:kernel:driver] Runs the stages of `start` (or a new state) by size and saves the state at every boundary.
pub async fn drive(stages: &dyn Stages, t: &mut Turn<'_>, prompt: &str, start: Option<KernelState>) -> Outcome {
    // A state that was saved before is a resume, and the prompt is feedback.
    let resumed = start.as_ref().is_some_and(|st| st.seq > 0);
    let mut st = match start {
        Some(st) => st,
        None => {
            let size = starting_size(t, prompt).await;
            KernelState::new(&t.session().0, size)
        }
    };
    match st.paused.take() {
        Some(PauseReason::CheckFailed) => st.check_round = 0,
        Some(PauseReason::VerifyRounds) => st.verify_round = 0,
        _ => {}
    }
    let mut run = Run { stages, t, st };
    match run.go(prompt, resumed).await {
        Ok(()) => Outcome::Finished,
        Err(outcome) => outcome,
    }
}

/// The boundary check of a checkpoint (`at_checkpoint` true), for the driver to call after each one.
pub async fn at_checkpoint(t: &mut Turn<'_>) -> BoundaryOutcome {
    let turn = t.number();
    let (agent, io) = t.split();
    boundary::apply(BoundaryCx { agent, io, turn, at_checkpoint: true, model_changed: false }).await
}

/// The model gate's run for one turn; `Drop` ends it, so a dropped or panicking turn does too.
struct GateRun(Option<Arc<ModelGate>>);

impl GateRun {
    fn begin(gate: Option<Arc<ModelGate>>) -> GateRun {
        if let Some(gate) = &gate {
            gate.begin_run();
        }
        GateRun(gate)
    }
}

impl Drop for GateRun {
    fn drop(&mut self) {
        if let Some(gate) = &self.0 {
            gate.end_run();
        }
    }
}

// [SOT:kernel:pipeline] The pipeline installed when `workflow.kernel.enabled` is true.
pub struct KernelPipeline;

impl Pipeline for KernelPipeline {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let saved = KernelState::load(t.db(), &t.session().0).map_err(EngineError::Internal)?;
            // Only an unfinished run that is paused, or asked for by `--resume` (which clears the pause first), is resumed.
            let open = saved.filter(|st| {
                st.stage != Stage::Done
                    && (st.milestones == 0 || st.milestone < st.milestones)
                    && (st.paused.is_some() || prompt == RESUME_PROMPT)
            });
            let _run = GateRun::begin(t.get::<ModelGate>());
            drive(&RealStages, t, &prompt, open).await;
            Ok(())
        })
    }
}

/// The stages over the real modules: `milestone::work`, `check::run`, `verify::run`, `revert::run`, `checkpoint::run`.
pub struct RealStages;

/// One agent run of the planner.
async fn ask(t: &mut Turn<'_>, prompt: &str) -> Result<(), String> {
    let (agent, io) = t.split();
    let outcome = agent.run(prompt.to_string(), io).await.map_err(|e| e.to_string())?;
    if matches!(&outcome.stop, StopReason::Other(reason) if reason == "error") {
        return Err("the model failed".to_string());
    }
    Ok(())
}

// [SOT:session:harness-origin] The kernel's nudge is stored as a harness message.
async fn ask_harness(t: &mut Turn<'_>, prompt: &str) -> Result<(), String> {
    let (agent, io) = t.split();
    let outcome = agent.run_harness(prompt.to_string(), io).await.map_err(|e| e.to_string())?;
    if matches!(&outcome.stop, StopReason::Other(reason) if reason == "error") {
        return Err("the model failed".to_string());
    }
    Ok(())
}

/// The task list the session agent stated this turn.
fn stated(t: &Turn<'_>, gate: &PlanGate) -> Option<Plan> {
    let stated = gate.current(t.session(), t.number(), None)?;
    let tasks = parse_tasks(stated.tasks.as_ref()?).ok()?;
    Some(Plan { understanding: stated.summary, tasks, decisions: Vec::new() })
}

async fn ask_plan(t: &mut Turn<'_>, gate: &PlanGate, prompt: &str) -> Result<Plan, String> {
    ask(t, prompt).await?;
    if let Some(plan) = stated(t, gate) {
        return Ok(plan);
    }
    gate.allow_revision(t.session(), t.number(), None);
    t.agent().reset_repeat_failures();
    ask_harness(t, PLAN_NUDGE).await?;
    stated(t, gate).ok_or_else(|| "no plan: the model did not call the plan tool with tasks".to_string())
}

impl Stages for RealStages {
    fn plan<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async move {
            let gate = cx.t.get::<PlanGate>().ok_or_else(|| "no plan gate in this session".to_string())?;
            let workflow = cx.t.get::<WorkflowState>();
            let (session, turn) = (cx.t.session().clone(), cx.t.number());
            // Nothing may be written while the plan is being made.
            if let Some(workflow) = &workflow {
                workflow.set_pending(&session, turn, true);
            }
            gate.set_gate_round(&session, turn, true);
            let planned = ask_plan(cx.t, &gate, prompt).await;
            if let Some(workflow) = &workflow {
                workflow.set_pending(&session, turn, false);
            }
            gate.set_gate_round(&session, turn, false);
            cx.t.agent().refresh_turn_parts();
            let list = plan_file::from_plan(&planned?);
            plan_file::write(&cx.t.shared().root, &session.0, &list)?;
            cx.st.plan_path = Some(format!(".teff/plans/{}.md", session.0));
            Ok(list)
        })
    }

    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move { milestone::work(cx.t, cx.st, milestone, feedback).await })
    }

    fn check<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move { check::run(cx.t, cx.st, milestone).await })
    }

    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move {
            let note = RunNote::load(&cx.t.shared().root, &cx.st.session);
            let rows = evidence::rows_for(cx.t.db(), &cx.st.session, &milestone.id).unwrap_or_default();
            let proof: Vec<String> = rows
                .iter()
                .map(|row| format!("{}: exit {}", row.command, row.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string())))
                .collect();
            verify::run(cx.t, cx.st, milestone, note.diff_base(), &proof.join("\n")).await
        })
    }

    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async move {
            let root = cx.t.shared().root.clone();
            let session = cx.st.session.clone();
            let note = RunNote::load(&root, &session);
            let mut current = milestone.clone();
            // The one milestone of a Medium run writes what changed since it began, and nothing that was changed before.
            if cx.st.size != Size::Large
                && let Some(git) = open_git(&root)
            {
                let changed = git.dirty().await.map_err(|e| e.to_string())?;
                current.write_set = changed.into_iter().filter(|p| !note.dirty.contains(p) && !p.starts_with(".teff/")).collect();
            }
            let plan_path = match &cx.st.plan_path {
                Some(path) => root.join(path),
                None => {
                    let path = plan_file::write(&root, &session, std::slice::from_ref(&current))?;
                    cx.st.plan_path = Some(format!(".teff/plans/{session}.md"));
                    path
                }
            };
            let reverted = match revert::try_added_tests_for(&root, note.diff_base(), &session).await {
                Ok(tests) => revert::run(cx.t, cx.st, &current, note.diff_base(), &tests).await,
                Err(why) => super::types::RevertOutcome::Skipped(why),
            };
            checkpoint::run(cx.t, cx.st, &current, &plan_path, reverted, verify).await
        })
    }
}
