//! The wave engine on a live turn: tasks through the runner, checks through the check runner, words to the user.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_gate::GateResult;
use teff_gate::plan::{Plan, TaskPlan};
use teff_store::ProjectRef;
use tokio::sync::{RwLock, watch};

use super::Wave;
use super::gate::{GateCommands, wave_commands};
use super::run::{CheckResult, WaveExec, WaveReview};
use crate::git::waves::WaveRefs;
use crate::git::worktree::{self, MergeOutcome, UnitVars, UnitWorktree};
use crate::tool::{self, UnitRoot};
use crate::config::Settings;
use crate::engine::Turn;
use crate::gate::{GateBridge, Outcome};
use crate::git::waves::DirtyAnswer;
use crate::git::{Git, GitPolicy};
use crate::protocol::{ApprovalDecision, Event, Role, SessionId, TextKind};
use crate::workflow::pipeline::{failed, issues, planned_size, rate, reviewer_error, stages_pass, status, writer_faults};
use crate::workflow::stages::Point;
use crate::workflow::store::{self, Row};
use crate::workflow::{GitFlow, Issue, RoutedTask, TaskReport, TaskRunner, WaveBrief, confidence, failure_detail, route};

/// What a task's first run decided, kept for its fix pass and its commit.
struct Seen {
    routed: RoutedTask,
    static_part: f32,
    judge_part: Option<f32>,
    report: Option<TaskReport>,
}

/// A writing task's worktree and the binding that points its agents at it.
struct Unit {
    wt: UnitWorktree,
    _bound: UnitRoot,
    /// Why the commit in the worktree failed; the merge then fails the task.
    commit_error: Option<String>,
}

/// `git.isolation = "worktree"` as the wave run uses it.
struct Iso {
    /// `${library}` of the worktree folder template.
    library: PathBuf,
    /// Task id to its worktree while the task runs.
    units: Mutex<HashMap<String, Unit>>,
    /// The leftovers of failed tasks were listed once for this plan.
    listed: AtomicBool,
}

/// One turn's side of the wave engine. Tasks run side by side under a shared turn when the runner allows it, else one at a time.
pub struct TurnExec<'a, 's> {
    t: RwLock<&'a mut Turn<'s>>,
    runner: Arc<dyn TaskRunner>,
    gate: Arc<GateBridge>,
    flow: Option<Arc<dyn GitFlow>>,
    git: Option<Git>,
    plan: &'a Plan,
    result: &'a GateResult,
    settings: Arc<Settings>,
    root: PathBuf,
    session: SessionId,
    turn: u32,
    plan_id: String,
    cancel: watch::Receiver<bool>,
    seen: Mutex<HashMap<String, Seen>>,
    iso: Option<Iso>,
    /// A blocking extra stage held the run.
    held: AtomicBool,
}

fn stopped(summary: &str) -> TaskReport {
    TaskReport { ok: false, summary: summary.into(), changed: Vec::new(), review: None, gate: None, deferred: Vec::new() }
}

impl<'a, 's> TurnExec<'a, 's> {
    pub fn new(t: &'a mut Turn<'s>, runner: Arc<dyn TaskRunner>, gate: Arc<GateBridge>, flow: Option<Arc<dyn GitFlow>>, plan: &'a Plan, result: &'a GateResult) -> Self {
        let (settings, root, session, turn) = (t.settings().clone(), t.shared().root.clone(), t.session().clone(), t.number());
        let project = ProjectRef { id: String::new(), name: String::new(), root: root.clone(), is_git: root.ancestors().any(|p| p.join(".git").exists()) };
        let git = Git::open(&root, &project);
        let plan_id = crate::git::kind::slug(&plan.understanding);
        let cancel = t.io().cancel_rx();
        let cfg = &settings.workflow.git;
        let iso = (git.is_some() && cfg.enabled && cfg.mode == "waves" && cfg.isolation == "worktree").then(|| {
            let shared = t.shared();
            let library = crate::workflow::reload::session_home(shared).map_or_else(|| shared.folder.clone(), |home| home.library());
            Iso { library, units: Mutex::new(HashMap::new()), listed: AtomicBool::new(false) }
        });
        Self { t: RwLock::new(t), runner, gate, flow, git, plan, result, settings, root, session, turn, plan_id, cancel, seen: Mutex::new(HashMap::new()), iso, held: AtomicBool::new(false) }
    }

    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }

    /// The turn back, and the final reports in plan order up to the first task that never ran.
    pub fn finish(self) -> (&'a mut Turn<'s>, Vec<TaskReport>) {
        let seen = self.seen.into_inner().unwrap_or_else(|p| p.into_inner());
        let mut reports = Vec::new();
        for task in &self.plan.tasks {
            match seen.get(&task.id).and_then(|s| s.report.clone()) {
                Some(report) => reports.push(report),
                None => break,
            }
        }
        if self.held.load(Ordering::SeqCst) {
            reports.iter_mut().for_each(|r| r.ok = false);
        }
        (self.t.into_inner(), reports)
    }

    fn seen<R>(&self, f: impl FnOnce(&mut HashMap<String, Seen>) -> R) -> R {
        f(&mut self.seen.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// One run of the runner: side by side under a shared turn, else alone under the whole turn.
    async fn call(&self, routed: &RoutedTask) -> TaskReport {
        if self.runner.concurrent() {
            let guard = self.t.read().await;
            self.runner.run_shared(&guard, self.plan, routed).await
        } else {
            let mut guard = self.t.write().await;
            self.runner.run(&mut guard, self.plan, routed).await
        }
    }

    async fn record(&self, routed: &RoutedTask, static_part: f32, judge_part: Option<f32>, outcome: &'static str) {
        let guard = self.t.read().await;
        let row = Row { session: &self.session, turn: self.turn, task: routed, static_difficulty: static_part, judge_difficulty: judge_part, outcome };
        store::record(guard.db(), row);
    }

    async fn first(&self, task: &TaskPlan) -> TaskReport {
        let (difficulty, static_part, judge_part, conf, role) = {
            let guard = self.t.read().await;
            let t: &Turn<'_> = &guard;
            if t.cancelled() {
                self.gate.set_outcome(&task.id, Outcome::Aborted, None);
                return stopped("cancelled");
            }
            let (difficulty, static_part, judge_part) = rate(t, &self.gate, task).await;
            let conf = confidence(self.result, &task.id);
            let role = route(conf, difficulty, &t.settings().workflow.routing);
            status(t, task, role, format!("difficulty {difficulty:.2} confidence {conf:.2}")).await;
            (difficulty, static_part, judge_part, conf, role)
        };
        let mut routed = RoutedTask { task: task.clone(), role, difficulty, confidence: conf, attempt: 1, fix: None };
        let mut report = self.call(&routed).await;
        if !self.cancelled() && failed(&report) && (!reviewer_error(&report) || writer_faults(&report)) {
            self.record(&routed, static_part, judge_part, "failure").await;
            routed.attempt = 2;
            routed.role = Role::Implementor;
            routed.fix = Some(issues(&report));
            {
                let guard = self.t.read().await;
                status(&guard, task, Role::Implementor, "review failed; one fix attempt".into()).await;
            }
            if !self.cancelled() {
                report = self.call(&routed).await;
            }
        }
        if self.cancelled() {
            self.record(&routed, static_part, judge_part, "aborted").await;
            self.gate.set_outcome(&task.id, Outcome::Aborted, None);
        } else {
            let bad = failed(&report);
            self.record(&routed, static_part, judge_part, if bad { "failure" } else { "success" }).await;
            self.gate.set_outcome(&task.id, if bad { Outcome::Failure } else { Outcome::Success }, None);
            if bad {
                let how = if reviewer_error(&report) { "failed, the reviewer erred twice" } else { "failed review twice" };
                self.error(format!("task {} {how}:\n{}", task.id, issues(&report).join("\n"))).await;
            }
        }
        self.seen(|m| m.insert(task.id.clone(), Seen { routed, static_part, judge_part, report: Some(report.clone()) }));
        report
    }

    /// The wave's fix pass for one task: the implementor answers the issues once.
    async fn fix(&self, task: &TaskPlan, found: Vec<String>) -> TaskReport {
        let prior = self.seen(|m| m.get(&task.id).map(|s| (s.routed.clone(), s.static_part, s.judge_part)));
        let (mut routed, static_part, judge_part) = prior.unwrap_or_else(|| (RoutedTask { task: task.clone(), role: Role::Implementor, difficulty: 1.0, confidence: 0.0, attempt: 1, fix: None }, 0.0, None));
        routed.attempt = 2;
        routed.role = Role::Implementor;
        routed.fix = Some(found);
        {
            let guard = self.t.read().await;
            if guard.cancelled() {
                return stopped("cancelled");
            }
            status(&guard, task, Role::Implementor, "wave review or gate failed; fix pass".into()).await;
        }
        let report = self.call(&routed).await;
        if !self.cancelled() {
            let bad = failed(&report);
            self.record(&routed, static_part, judge_part, if bad { "failure" } else { "success" }).await;
            self.gate.set_outcome(&task.id, if bad { Outcome::Failure } else { Outcome::Success }, None);
            if bad {
                self.error(format!("task {} failed its fix pass:\n{}", task.id, issues(&report).join("\n"))).await;
            }
        }
        self.seen(|m| m.insert(task.id.clone(), Seen { routed, static_part, judge_part, report: Some(report.clone()) }));
        report
    }

    fn units<R>(&self, f: impl FnOnce(&mut HashMap<String, Unit>) -> R) -> Option<R> {
        let iso = self.iso.as_ref()?;
        Some(f(&mut iso.units.lock().unwrap_or_else(|p| p.into_inner())))
    }

    /// Lists the worktrees failed tasks left, once per plan.
    async fn leftovers(&self, git: &Git, dir: &Path) {
        if let Ok(left) = worktree::list(git, dir).await
            && !left.is_empty()
        {
            let names: Vec<String> = left.iter().map(|w| w.path.display().to_string()).collect();
            self.say(TextKind::Finding, format!("worktrees left by failed tasks: {}; `teff worktrees prune` removes them", names.join(", "))).await;
        }
    }

    /// Writes the unit merge commit to `commits`; a failure is told, never fatal to the merge.
    async fn record_merge(&self, git: &Git, parent: Option<String>, unit_branch: &str, paths: &[String]) {
        let guard = self.t.read().await;
        let t: &Turn<'_> = &guard;
        let Some(policy) = t.get::<GitPolicy>() else { return };
        if let Err(e) = policy.record_merge(t, git, parent, unit_branch, paths).await {
            t.io().emit(Event::Text { kind: TextKind::Finding, text: format!("the merge of {unit_branch} was not recorded: {e}"), done: true }).await;
        }
    }

    /// Commits a passed task's files inside its worktree through the git policy; the reason it did not is kept for the merge.
    async fn commit_unit(&self, task: &TaskPlan, report: &TaskReport, path: &Path) {
        if !report.ok || report.review.as_ref().is_some_and(|v| !v.approved) {
            return;
        }
        if let Err(why) = self.unit_commit(task, report, path).await {
            self.units(|m| m.get_mut(&task.id).map(|u| u.commit_error = Some(why)));
        }
    }

    async fn unit_commit(&self, task: &TaskPlan, report: &TaskReport, path: &Path) -> Result<(), String> {
        let project = ProjectRef { id: String::new(), name: String::new(), root: path.to_path_buf(), is_git: true };
        let unit = Git::open(path, &project).ok_or_else(|| "the unit worktree is not a git checkout".to_string())?;
        let routed = self
            .seen(|m| m.get(&task.id).map(|s| s.routed.clone()))
            .unwrap_or_else(|| RoutedTask { task: task.clone(), role: Role::Implementor, difficulty: 1.0, confidence: 0.0, attempt: 1, fix: None });
        let guard = self.t.read().await;
        let t: &Turn<'_> = &guard;
        let Some(policy) = t.get::<GitPolicy>() else { return Err("the git policy is not installed, so nothing can be committed".into()) };
        policy.unit_done(t, self.plan, &routed, report, &unit).await
    }

    async fn say(&self, kind: TextKind, text: String) {
        let guard = self.t.read().await;
        guard.io().emit(Event::Text { kind, text, done: true }).await;
    }
}

impl WaveExec for TurnExec<'_, '_> {
    fn run_task<'a>(&'a self, task: &'a TaskPlan, fix: Option<Vec<String>>) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            match fix {
                None => self.first(task).await,
                Some(found) => self.fix(task, found).await,
            }
        })
    }

    fn task_done<'a>(&'a self, task: &'a TaskPlan, report: &'a TaskReport) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // In a worktree the task commits there; the flow's commit would look at the project tree.
            if let Some(path) = self.units(|m| m.get(&task.id).map(|u| u.wt.path.clone())).flatten() {
                self.commit_unit(task, report, &path).await;
                return;
            }
            let (Some(flow), Some(routed)) = (&self.flow, self.seen(|m| m.get(&task.id).map(|s| s.routed.clone()))) else { return };
            let mut guard = self.t.write().await;
            flow.task_done(&mut guard, self.plan, &routed, report).await;
        })
    }

    fn aborted<'a>(&'a self, task: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.gate.set_outcome(task, Outcome::Aborted, None) })
    }

    fn stages<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let size = planned_size(self.plan);
            let mut guard = self.t.write().await;
            if stages_pass(&mut guard, Point::Work, size).await && stages_pass(&mut guard, Point::Check, size).await {
                return Ok(());
            }
            self.held.store(true, Ordering::SeqCst);
            Err("a blocking stage held the run".into())
        })
    }

    fn gate_commands<'a>(&'a self, wave: &'a Wave, changed: &'a [String]) -> BoxFuture<'a, GateCommands> {
        Box::pin(async move {
            let (settings, wave, changed, root, plan_id) = (self.settings.clone(), wave.clone(), changed.to_vec(), self.root.clone(), self.plan_id.clone());
            let built = tokio::task::spawn_blocking(move || wave_commands(&settings.workflow.waves, &settings.workflow.checks, &wave, &plan_id, &changed, &root)).await;
            built.unwrap_or_default()
        })
    }

    fn check<'a>(&'a self, command: &'a str) -> BoxFuture<'a, CheckResult> {
        Box::pin(async move {
            let guard = self.t.read().await;
            let run = crate::gate::runner::run(command, &self.root, guard.io()).await;
            CheckResult { ok: run.ok, detail: if run.ok { String::new() } else { failure_detail(&run) } }
        })
    }

    fn changed<'a>(&'a self, base: &'a str) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async move {
            let Some(git) = self.git.as_ref().filter(|_| !base.is_empty()) else { return Vec::new() };
            let mut files: Vec<String> = Vec::new();
            for args in [vec!["diff", "--name-only", base], vec!["ls-files", "--others", "--exclude-standard"]] {
                if let Ok(out) = git.run(&args).await {
                    files.extend(out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
                }
            }
            files.sort();
            files.dedup();
            files
        })
    }

    fn head<'a>(&'a self) -> BoxFuture<'a, String> {
        Box::pin(async move {
            let Some(git) = &self.git else { return String::new() };
            git.run(&["rev-parse", "--verify", "HEAD"]).await.map(|s| s.trim().to_string()).unwrap_or_default()
        })
    }

    fn review<'a>(&'a self, req: &'a WaveReview<'a>) -> BoxFuture<'a, Result<Option<Vec<Issue>>, String>> {
        Box::pin(async move {
            let gate = req.gate.checks.iter().map(|c| format!("{} {}", if c.passed { "passed" } else { "FAILED" }, c.command)).collect();
            let brief = WaveBrief {
                wave: req.wave.id.clone(),
                base_sha: req.wave.base_sha.clone(),
                files: req.files.to_vec(),
                tasks: req.tasks.iter().map(|t| (*t).clone()).collect(),
                gate,
            };
            let guard = self.t.read().await;
            match self.runner.review_wave(&guard, &brief).await {
                None => Ok(None),
                Some(found) => found.map(Some),
            }
        })
    }

    fn note<'a>(&'a self, text: String) -> BoxFuture<'a, ()> {
        Box::pin(self.say(TextKind::Finding, text))
    }

    fn error<'a>(&'a self, text: String) -> BoxFuture<'a, ()> {
        Box::pin(self.say(TextKind::Error, text))
    }

    fn status<'a>(&'a self, text: String) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let guard = self.t.read().await;
            guard.io().emit(Event::StatusNote { key: "wave".into(), text }).await;
        })
    }

    fn cancelled(&self) -> bool {
        *self.cancel.borrow() || self.t.try_read().is_ok_and(|t| t.cancelled())
    }

    fn git_before<'a>(&'a self, action: &'a str, args: &'a [&'a str]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let guard = self.t.read().await;
            let t: &Turn<'_> = &guard;
            match t.get::<GitPolicy>() {
                Some(policy) => policy.pre_git(t, action, args).await,
                None => Ok(()),
            }
        })
    }

    fn ask_dirty<'a>(&'a self, files: usize) -> BoxFuture<'a, Option<DirtyAnswer>> {
        Box::pin(async move {
            let guard = self.t.read().await;
            let asked = guard.approve(format!("working tree has {files} uncommitted files"), "continue?".into()).await;
            (asked != ApprovalDecision::Deny).then_some(DirtyAnswer::Continue)
        })
    }

    fn push_wave<'a>(&'a self, branches: &'a [String], tag: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async move {
            let guard = self.t.read().await;
            let t: &Turn<'_> = &guard;
            let Some(policy) = t.get::<GitPolicy>() else { return Err("the git policy is not installed, so nothing can be pushed".into()) };
            policy.push_wave_report(t, branches, tag).await.map_err(|e| e.to_string())
        })
    }

    fn branch<'a>(&'a self) -> BoxFuture<'a, String> {
        Box::pin(async move {
            let Some(git) = &self.git else { return String::new() };
            git.current_branch().await.ok().flatten().unwrap_or_default()
        })
    }

    fn unit_start<'a>(&'a self, wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (Some(iso), Some(git)) = (&self.iso, &self.git) else { return Ok(()) };
            // Only a task that writes gets a worktree.
            if task.write_set.is_empty() {
                return Ok(());
            }
            let cfg = &self.settings.workflow.git;
            let vars = UnitVars { plan: &self.plan_id, wave: &wave.id, unit: &task.id, library: &iso.library, root: &self.root };
            let dir = worktree::base_dir(&cfg.worktree_dir, &vars).map_err(|e| e.to_string())?;
            if !iso.listed.swap(true, Ordering::SeqCst) {
                self.leftovers(git, &dir).await;
            }
            let branch = worktree::unit_branch(&cfg.unit_branch, &vars).map_err(|e| e.to_string())?;
            let path = worktree::unit_dir(&dir, &vars);
            let shown = path.to_string_lossy();
            self.git_before("branch", &["worktree", "add", &shown, "-b", &branch, &refs.integ]).await?;
            let wt = worktree::add(git, &path, &branch, &refs.integ).await.map_err(|e| e.to_string())?;
            let bound = tool::bind_unit_root(&self.session, &task.write_set, wt.path.clone());
            self.units(|m| m.insert(task.id.clone(), Unit { wt, _bound: bound, commit_error: None }));
            Ok(())
        })
    }

    fn unit_end<'a>(&'a self, _wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan, passed: bool) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(git) = &self.git else { return Ok(()) };
            let Some(unit) = self.units(|m| m.remove(&task.id)).flatten() else { return Ok(()) };
            let wt = &unit.wt;
            let kept = format!("worktree {} stays on {}", wt.path.display(), wt.branch);
            if !passed {
                self.say(TextKind::Finding, format!("task {}: {kept}", task.id)).await;
                return Ok(());
            }
            if let Some(why) = &unit.commit_error {
                return Err(format!("commit in its worktree failed: {why}; {kept}"));
            }
            let subject = worktree::merge_subject(&wt.branch);
            self.git_before("merge", &["merge", "--no-ff", "--no-edit", "-m", &subject, &wt.branch]).await.map_err(|why| format!("{why}; {kept}"))?;
            // The tip the merge builds on, read while the main tree is on the integration branch.
            let parent = if git.current_branch().await.ok().flatten().as_deref() == Some(refs.integ.as_str()) {
                git.run(&["rev-parse", "--verify", "HEAD"]).await.ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
            } else {
                None
            };
            match worktree::merge(git, wt, &refs.integ).await {
                Ok(MergeOutcome::Merged) => {
                    self.record_merge(git, parent, &wt.branch, &task.write_set).await;
                    if let Err(e) = worktree::remove(git, wt).await {
                        self.say(TextKind::Finding, format!("task {}: merged; {kept}: {e}", task.id)).await;
                    }
                    Ok(())
                }
                Ok(MergeOutcome::Conflict(paths)) => Err(format!("merge conflict in {}; {kept}", paths.join(", "))),
                Err(e) => Err(format!("merge failed: {e}; {kept}")),
            }
        })
    }

    fn unit_discard<'a>(&'a self, _wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(git) = &self.git else { return Ok(()) };
            let Some(unit) = self.units(|m| m.remove(&task.id)).flatten() else { return Ok(()) };
            let wt = &unit.wt;
            match worktree::discard_if_empty(git, wt, &refs.integ).await {
                Ok(true) => Ok(()),
                Ok(false) => {
                    self.say(TextKind::Finding, format!("task {}: worktree {} stays on {}", task.id, wt.path.display(), wt.branch)).await;
                    Ok(())
                }
                Err(e) => Err(format!("worktree {} stays on {}: {e}", wt.path.display(), wt.branch)),
            }
        })
    }
}
