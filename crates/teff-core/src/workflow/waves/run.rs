//! Running a wave plan: tasks side by side, the gate, one review and fix pass, ship and CI.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, join_all};
use teff_gate::plan::{Plan, TaskPlan, inside};

use super::gate::{GateCommands, WaveGate, run_gate};
use super::view::{WaveBoard, WaveState};
use super::{Wave, WaveHooks, WavePlan};
use crate::ci::{CiProvider, CiState, RunRef};
use crate::config::Workflow;
use crate::config::rules::duration_ms;
use crate::git::runner::GitError;
use crate::git::waves::{DirtyAnswer, ShipMode, ShipOutcome, WaveGit, WaveGuard, WaveRefs};
use crate::workflow::{Issue, TaskReport};

/// One check run through the check runner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckResult {
    pub ok: bool,
    /// The first error or the tail of the output of a failed check.
    pub detail: String,
}

/// What the reviewer of a wave is given.
pub struct WaveReview<'a> {
    pub wave: &'a Wave,
    /// The wave's tasks: their spec and what must be true when done.
    pub tasks: Vec<&'a TaskPlan>,
    /// Files changed since the wave base.
    pub files: &'a [String],
    pub gate: &'a WaveGate,
}

/// What the engine asks of the session: running a task, a check, a review, and the words to the user.
pub trait WaveExec: Send + Sync {
    /// One task: `fix` is `None` for its first run and the issues to answer for the fix pass.
    fn run_task<'a>(&'a self, task: &'a TaskPlan, fix: Option<Vec<String>>) -> BoxFuture<'a, TaskReport>;
    /// Called one task at a time, in order, after a batch of tasks ran (the commit of the task).
    fn task_done<'a>(&'a self, _task: &'a TaskPlan, _report: &'a TaskReport) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// A task that never ran because the plan stopped.
    fn aborted<'a>(&'a self, _task: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// The extra stages of a wave, before its ship; `Err` is why the plan stops.
    fn stages<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn gate_commands<'a>(&'a self, wave: &'a Wave, changed: &'a [String]) -> BoxFuture<'a, GateCommands>;
    fn check<'a>(&'a self, command: &'a str) -> BoxFuture<'a, CheckResult>;
    /// Files changed since `base` (empty when there is no base).
    fn changed<'a>(&'a self, base: &'a str) -> BoxFuture<'a, Vec<String>>;
    /// The current commit, empty without a repository.
    fn head<'a>(&'a self) -> BoxFuture<'a, String> {
        Box::pin(async { String::new() })
    }
    /// The issues of the wave's reviewer; `Ok(None)` when there is no reviewer to ask.
    fn review<'a>(&'a self, req: &'a WaveReview<'a>) -> BoxFuture<'a, Result<Option<Vec<Issue>>, String>>;
    fn note<'a>(&'a self, text: String) -> BoxFuture<'a, ()>;
    fn error<'a>(&'a self, text: String) -> BoxFuture<'a, ()>;
    /// The status line note `wave W2 3/5`; empty removes it.
    fn status<'a>(&'a self, text: String) -> BoxFuture<'a, ()>;
    fn cancelled(&self) -> bool;
    /// The `pre_git` hooks for a wave git action; `Err` is the hook's reason.
    fn git_before<'a>(&'a self, _action: &'a str, _args: &'a [&'a str]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// The dirty-tree question; `None`: nobody to ask, or the user said no.
    fn ask_dirty<'a>(&'a self, _files: usize) -> BoxFuture<'a, Option<DirtyAnswer>> {
        Box::pin(async { None })
    }
    /// Pushes branches and a tag by the push kinds; the reasons of the refs that were not pushed.
    fn push_wave<'a>(&'a self, _branches: &'a [String], _tag: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// The branch the checkout is on, empty when there is none.
    fn branch<'a>(&'a self) -> BoxFuture<'a, String> {
        Box::pin(async { String::new() })
    }
    // S1 task hooks of `git.isolation = "worktree"` (22/06): a worktree before a writing task runs, its merge after
    /// Before a task runs: its worktree on a unit branch from the integration branch; the default does nothing.
    fn unit_start<'a>(&'a self, _wave: &'a Wave, _refs: &'a WaveRefs, _task: &'a TaskPlan) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// After a task: `passed` merges its unit branch into the integration branch (`Err` fails the task, a conflict names its paths); else the worktree stays.
    fn unit_end<'a>(&'a self, _wave: &'a Wave, _refs: &'a WaveRefs, _task: &'a TaskPlan, _passed: bool) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    /// A started task whose batch ended before it ran: its worktree goes when it holds no work, else it stays; the default is `unit_end(.., false)`.
    fn unit_discard<'a>(&'a self, wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan) -> BoxFuture<'a, Result<(), String>> {
        self.unit_end(wave, refs, task, false)
    }
}

/// The session's side of the wave git flow, through the executor.
struct ExecGuard<'a>(&'a dyn WaveExec);

impl WaveGuard for ExecGuard<'_> {
    fn before<'a>(&'a self, action: &'a str, args: &'a [&'a str]) -> BoxFuture<'a, Result<(), String>> {
        self.0.git_before(action, args)
    }

    fn ask_dirty<'a>(&'a self, files: usize) -> BoxFuture<'a, Option<DirtyAnswer>> {
        self.0.ask_dirty(files)
    }

    fn push<'a>(&'a self, branches: &'a [String], tag: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        self.0.push_wave(branches, tag)
    }
}

/// S2 as the engine uses it.
pub trait WaveGitOps: Send + Sync {
    fn start_wave<'a>(&'a self, wave: &'a Wave) -> BoxFuture<'a, Result<WaveRefs, GitError>>;
    fn ship<'a>(&'a self, refs: &'a WaveRefs, mode: ShipMode) -> BoxFuture<'a, Result<ShipOutcome, GitError>>;
    /// `start_wave` with the session's hooks and questions.
    fn start_wave_with<'a>(&'a self, wave: &'a Wave, _guard: &'a dyn WaveGuard) -> BoxFuture<'a, Result<WaveRefs, GitError>> {
        self.start_wave(wave)
    }
    /// `ship` with the session's hooks and pushes.
    fn ship_with<'a>(&'a self, refs: &'a WaveRefs, mode: ShipMode, _guard: &'a dyn WaveGuard) -> BoxFuture<'a, Result<ShipOutcome, GitError>> {
        self.ship(refs, mode)
    }
}

impl WaveGitOps for WaveGit<'_> {
    fn start_wave<'a>(&'a self, wave: &'a Wave) -> BoxFuture<'a, Result<WaveRefs, GitError>> {
        Box::pin(WaveGit::start_wave(self, wave))
    }

    fn ship<'a>(&'a self, refs: &'a WaveRefs, mode: ShipMode) -> BoxFuture<'a, Result<ShipOutcome, GitError>> {
        Box::pin(WaveGit::ship(self, refs, mode))
    }

    fn start_wave_with<'a>(&'a self, wave: &'a Wave, guard: &'a dyn WaveGuard) -> BoxFuture<'a, Result<WaveRefs, GitError>> {
        Box::pin(WaveGit::start_wave_with(self, wave, guard))
    }

    fn ship_with<'a>(&'a self, refs: &'a WaveRefs, mode: ShipMode, guard: &'a dyn WaveGuard) -> BoxFuture<'a, Result<ShipOutcome, GitError>> {
        Box::pin(WaveGit::ship_with(self, refs, mode, guard))
    }
}

/// `git.ship` as a mode.
pub fn ship_mode(text: &str) -> ShipMode {
    match text {
        "merge-no-ff" => ShipMode::MergeNoFf,
        "squash" => ShipMode::Squash,
        "pr" => ShipMode::Pr,
        _ => ShipMode::Off,
    }
}

/// The `[ci]` keys the engine reads.
#[derive(Clone, Debug)]
pub struct CiOpts {
    pub per_plan: bool,
    pub dispatch: bool,
    pub timeout: Duration,
    pub poll: Duration,
    pub block: bool,
}

/// The keys the engine reads.
#[derive(Clone, Debug)]
pub struct WaveOpts {
    pub max_parallel: usize,
    pub review_per_wave: bool,
    /// `None` without the wave git flow: nothing is started or shipped.
    pub ship: Option<ShipMode>,
    pub ci: Option<CiOpts>,
    /// `git.ship_requires` names `ci`: CI passes before the ship.
    pub ci_before_ship: bool,
}

impl WaveOpts {
    pub fn from_cfg(wf: &Workflow, max_parallel: u32) -> Self {
        let ci = (wf.ci.when != "off").then(|| CiOpts {
            per_plan: wf.ci.when == "per_plan",
            dispatch: wf.ci.trigger == "dispatch",
            timeout: Duration::from_millis(duration_ms(&wf.ci.timeout).unwrap_or(3_600_000)),
            poll: Duration::from_millis(duration_ms(&wf.ci.poll).unwrap_or(30_000)),
            block: wf.ci.enforce == "block",
        });
        Self {
            max_parallel: max_parallel.max(1) as usize,
            review_per_wave: wf.review.when == "per_wave",
            ship: (wf.git.enabled && wf.git.mode == "waves").then(|| ship_mode(&wf.git.ship)),
            ci,
            ci_before_ship: wf.git.ship_requires.iter().any(|r| r == "ci"),
        }
    }

    fn ci_per_wave(&self) -> bool {
        self.ci.as_ref().is_some_and(|c| !c.per_plan)
    }
}

/// Everything one run of a wave plan uses.
pub struct WaveEnv<'a> {
    pub plan: &'a Plan,
    pub exec: &'a dyn WaveExec,
    pub git: Option<&'a dyn WaveGitOps>,
    pub ci: Option<&'a dyn CiProvider>,
    pub hooks: Vec<&'a dyn WaveHooks>,
    pub board: Option<&'a WaveBoard>,
    pub opts: WaveOpts,
}

/// How a run of a wave plan ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// Ids of the waves that shipped, in order.
    pub shipped: Vec<String>,
    /// The wave that stopped the plan and why.
    pub stopped: Option<(String, String)>,
}

fn bad(r: &TaskReport) -> bool {
    !r.ok || r.review.as_ref().is_some_and(|v| !v.approved)
}

impl WaveEnv<'_> {
    fn mark(&self, wave: &str, state: WaveState) {
        if let Some(board) = self.board {
            board.state(wave, state);
        }
    }

    fn tasks_of(&self, wave: &Wave) -> Vec<&TaskPlan> {
        wave.tasks.iter().filter_map(|id| self.plan.tasks.iter().find(|t| &t.id == id)).collect()
    }
}

/// The file of an issue location `file:line`.
fn path_of(location: &str) -> &str {
    let mut path = location.trim();
    while let Some((head, tail)) = path.rsplit_once(':') {
        if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        path = head;
    }
    path
}

type Assigned = (HashMap<String, Vec<String>>, Vec<String>);

/// Issues to the task whose write set holds their file; the rest are wave-wide.
fn assign(issues: &[Issue], tasks: &[&TaskPlan]) -> Assigned {
    let mut out: Assigned = (HashMap::new(), Vec::new());
    for issue in issues {
        let text = format!("{} {}: {}", issue.severity, issue.location, issue.text);
        match tasks.iter().find(|t| inside(path_of(&issue.location), &t.write_set)) {
            Some(task) => out.0.entry(task.id.clone()).or_default().push(text),
            None => out.1.push(text),
        }
    }
    out
}

/// The tasks of a batch side by side, up to `max_parallel` at a time; no later batch starts after a failure.
async fn run_tasks(
    env: &WaveEnv<'_>,
    wave: &Wave,
    refs: Option<&WaveRefs>,
    tasks: &[&TaskPlan],
    fixes: &HashMap<String, Vec<String>>,
    ran: &mut HashSet<String>,
    done: &mut HashSet<String>,
) -> Result<(), String> {
    let mut failed: Vec<String> = Vec::new();
    for batch in tasks.chunks(env.opts.max_parallel) {
        if env.exec.cancelled() || !failed.is_empty() {
            break;
        }
        // Worktrees first, in order; a failed start ends the batch and keeps what was made.
        let mut started: Vec<&TaskPlan> = Vec::new();
        if let Some(refs) = refs {
            for task in batch {
                match env.exec.unit_start(wave, refs, task).await {
                    Ok(()) => started.push(task),
                    Err(why) => {
                        failed.push(format!("task {}: worktree: {why}", task.id));
                        break;
                    }
                }
            }
            if !failed.is_empty() {
                for task in started {
                    let _ = env.exec.unit_discard(wave, refs, task).await;
                }
                break;
            }
        }
        let reports = join_all(batch.iter().map(|t| env.exec.run_task(t, fixes.get(&t.id).cloned()))).await;
        for (task, report) in batch.iter().zip(&reports) {
            ran.insert(task.id.clone());
            env.exec.task_done(task, report).await;
            let mut broke = bad(report);
            let mut why = report.summary.clone();
            if let Some(refs) = refs
                && let Err(merge) = env.exec.unit_end(wave, refs, task, !broke).await
                && !broke
            {
                broke = true;
                why = merge;
            }
            for hook in &env.hooks {
                hook.on_task_done(wave, &task.id, !broke);
            }
            if broke {
                done.remove(&task.id);
                failed.push(format!("task {}: {why}", task.id));
            } else {
                done.insert(task.id.clone());
                if let Some(board) = env.board {
                    board.done(&wave.id, done.len());
                }
                env.exec.status(format!("wave {} {}/{}", wave.id, done.len(), wave.tasks.len())).await;
            }
        }
    }
    if env.exec.cancelled() {
        return Err("cancelled".into());
    }
    if failed.is_empty() { Ok(()) } else { Err(failed.join("; ")) }
}

async fn gate_once(env: &WaveEnv<'_>, wave: &Wave) -> (WaveGate, Vec<String>) {
    env.mark(&wave.id, WaveState::Gate);
    let changed = env.exec.changed(&wave.base_sha).await;
    let commands = env.exec.gate_commands(wave, &changed).await;
    let gate = run_gate(env.exec, &commands).await;
    for hook in &env.hooks {
        hook.on_gate(env.plan, wave, &gate.checks);
    }
    (gate, changed)
}

/// One reviewer for the wave, asked twice at most when it errs.
async fn review_once(env: &WaveEnv<'_>, wave: &Wave, tasks: &[&TaskPlan], files: &[String], gate: &WaveGate) -> Result<Vec<Issue>, String> {
    env.mark(&wave.id, WaveState::Review);
    let request = WaveReview { wave, tasks: tasks.to_vec(), files, gate };
    let mut why = String::new();
    for _ in 0..2 {
        if env.exec.cancelled() {
            return Err("cancelled".into());
        }
        match env.exec.review(&request).await {
            Ok(Some(issues)) => {
                for hook in &env.hooks {
                    hook.on_review(wave, issues.len());
                }
                return Ok(issues);
            }
            Ok(None) => {
                env.exec.note(format!("wave {}: no reviewer is available; the wave is not reviewed", wave.id)).await;
                return Ok(Vec::new());
            }
            Err(e) => why = e,
        }
    }
    Err(format!("the reviewer erred twice: {why}"))
}

/// A CI result that is not a pass: refused under `block`, a finding under `warn`.
async fn conclude(env: &WaveEnv<'_>, o: &CiOpts, wave: &str, why: String) -> Result<(), String> {
    if o.block {
        return Err(format!("ci: {why}"));
    }
    env.exec.note(format!("wave {wave}: ci: {why}")).await;
    Ok(())
}

/// CI for a ref and commit: trigger it or find the run, wait up to the timeout, then apply `ci.enforce`.
async fn ci_step(env: &WaveEnv<'_>, wave: &str, git_ref: &str, sha: &str) -> Result<(), String> {
    let (Some(ci), Some(o)) = (env.ci, env.opts.ci.as_ref()) else { return Ok(()) };
    env.mark(wave, WaveState::Ci);
    if o.dispatch && git_ref.is_empty() {
        return conclude(env, o, wave, "no branch to trigger ci on".into()).await;
    }
    let (deadline, poll) = (Instant::now() + o.timeout, o.poll.max(Duration::from_millis(1)));
    let mut run: Option<RunRef> = None;
    if o.dispatch {
        match ci.trigger(git_ref).await {
            Ok(found) => run = Some(found),
            Err(e) => return conclude(env, o, wave, format!("trigger failed: {e}")).await,
        }
    } else {
        loop {
            match ci.find(sha).await {
                Ok(Some(found)) => {
                    run = Some(found);
                    break;
                }
                Ok(None) => {}
                Err(e) => return conclude(env, o, wave, format!("lookup failed: {e}")).await,
            }
            if Instant::now() >= deadline || env.exec.cancelled() {
                break;
            }
            tokio::time::sleep(poll).await;
        }
    }
    let Some(run) = run else { return conclude(env, o, wave, format!("no run found for {sha} before the timeout")).await };
    loop {
        match ci.status(&run).await {
            Ok(CiState::Passed) => {
                env.exec.note(format!("wave {wave}: ci passed {}", run.url)).await;
                return Ok(());
            }
            Ok(CiState::Failed { url, summary }) => return conclude(env, o, wave, format!("failed: {summary} {url}")).await,
            Ok(CiState::Pending) => {}
            Err(e) => return conclude(env, o, wave, format!("status failed: {e}")).await,
        }
        if Instant::now() >= deadline || env.exec.cancelled() {
            return conclude(env, o, wave, format!("not finished within {}s: {}", o.timeout.as_secs(), run.url)).await;
        }
        tokio::time::sleep(poll).await;
    }
}

/// Where a shipped wave left its work: the ref CI runs on, and whether that ref still has to be pushed.
struct Shipped {
    git_ref: String,
    push_needed: bool,
}

/// CI on a ref; `push` first puts the ref on the remote (a run is found or triggered only for a pushed ref).
async fn ci_on(env: &WaveEnv<'_>, wave: &str, git_ref: &str, sha: &str, push: bool) -> Result<(), String> {
    let (Some(_), Some(o)) = (env.ci, env.opts.ci.as_ref()) else { return Ok(()) };
    if push {
        let skipped = env.exec.push_wave(std::slice::from_ref(&git_ref.to_string()), "").await;
        match skipped {
            Ok(why) if why.is_empty() => {}
            Ok(why) => return conclude(env, o, wave, format!("{git_ref} was not pushed: {}", why.join("; "))).await,
            Err(e) => return conclude(env, o, wave, format!("push failed: {e}")).await,
        }
    }
    ci_step(env, wave, git_ref, sha).await
}

/// The ship step and, after it, CI; the error is why the plan stops here.
async fn ship(env: &WaveEnv<'_>, wave: &Wave, refs: Option<&WaveRefs>) -> Result<Shipped, String> {
    let id = &wave.id;
    let guard = ExecGuard(env.exec);
    let integ = match refs {
        Some(r) => r.integ.clone(),
        None => env.exec.branch().await,
    };
    let mut sha = env.exec.head().await;
    if env.opts.ci_before_ship && env.opts.ci_per_wave() {
        ci_on(env, id, &integ, &sha, refs.is_some()).await?;
    }
    let mut git_ref = integ;
    let mut push_needed = refs.is_some();
    if let (Some(git), Some(refs), Some(mode)) = (env.git, refs, env.opts.ship) {
        let outcome = git.ship_with(refs, mode, &guard).await.map_err(|e| format!("ship failed: {e}"))?;
        for hook in &env.hooks {
            hook.on_ship(wave, &outcome);
        }
        match &outcome {
            ShipOutcome::Merged { sha: merged, .. } => {
                sha = merged.clone();
                git_ref = refs.base.clone();
                push_needed = false;
            }
            ShipOutcome::PullRequest(pr) => {
                env.exec.note(format!("wave {id}: pull request {} {}", pr.number, pr.url)).await;
                push_needed = false;
            }
            ShipOutcome::Left { reason } if mode != ShipMode::Off => return Err(format!("not shipped: {reason}")),
            ShipOutcome::Left { reason } => env.exec.note(format!("wave {id}: left on {}: {reason}", refs.integ)).await,
        }
    }
    if !env.opts.ci_before_ship && env.opts.ci_per_wave() {
        ci_on(env, id, &git_ref, &sha, push_needed).await?;
    }
    Ok(Shipped { git_ref, push_needed })
}

/// One wave from its start to its ship; the error is why the plan stops here.
async fn run_wave(env: &WaveEnv<'_>, wave: &mut Wave, ran: &mut HashSet<String>) -> Result<Shipped, String> {
    let id = wave.id.clone();
    env.mark(&id, WaveState::Running);
    let refs = match (env.git, env.opts.ship) {
        (Some(git), Some(_)) => Some(git.start_wave_with(wave, &ExecGuard(env.exec)).await.map_err(|e| format!("start failed: {e}"))?),
        _ => None,
    };
    wave.base_sha = env.exec.head().await;
    for hook in &env.hooks {
        hook.on_start(env.plan, wave);
    }
    let tasks = env.tasks_of(wave);
    let mut done: HashSet<String> = HashSet::new();
    env.exec.status(format!("wave {id} 0/{}", wave.tasks.len())).await;
    run_tasks(env, wave, refs.as_ref(), &tasks, &HashMap::new(), ran, &mut done).await?;

    let (mut gate, changed) = gate_once(env, wave).await;
    let mut issues = Vec::new();
    if env.opts.review_per_wave {
        issues = review_once(env, wave, &tasks, &changed, &gate).await?;
    } else if !gate.passed() {
        return Err(format!("the wave gate failed: {}", gate.failures.join("; ")));
    }
    let (blocking, minor): (Vec<Issue>, Vec<Issue>) = issues.into_iter().partition(|i| !i.severity.eq_ignore_ascii_case("minor"));
    for issue in &minor {
        env.exec.note(format!("wave {id} review (minor): {} {}: {}", issue.severity, issue.location, issue.text)).await;
    }
    if !blocking.is_empty() || !gate.passed() {
        let (mapped, mut wide) = assign(&blocking, &tasks);
        wide.extend(gate.failures.iter().map(|f| format!("wave gate: {f}")));
        let targets: Vec<&TaskPlan> = tasks.iter().copied().filter(|t| !wide.is_empty() || mapped.contains_key(&t.id)).collect();
        let fixes: HashMap<String, Vec<String>> = targets
            .iter()
            .map(|t| (t.id.clone(), mapped.get(&t.id).cloned().unwrap_or_default().into_iter().chain(wide.clone()).collect()))
            .collect();
        let names: Vec<&str> = targets.iter().map(|t| t.id.as_str()).collect();
        env.exec.note(format!("wave {id}: fix pass for {}", names.join(", "))).await;
        env.mark(&id, WaveState::Running);
        run_tasks(env, wave, refs.as_ref(), &targets, &fixes, ran, &mut done).await?;
        gate = gate_once(env, wave).await.0;
        if !gate.passed() {
            return Err(format!("the wave gate failed after the fix pass: {}", gate.failures.join("; ")));
        }
    }
    if !gate.passed() {
        return Err("the wave gate is red".into());
    }
    env.exec.stages().await?;
    ship(env, wave, refs.as_ref()).await
}

/// The waves in order; a wave that fails stops the plan and ships nothing after it.
pub async fn run_waves(waves: &WavePlan, env: &WaveEnv<'_>) -> RunSummary {
    if let Some(board) = env.board {
        board.set(&waves.waves, &waves.findings);
    }
    for finding in &waves.findings {
        env.exec.note(format!("waves: {finding}")).await;
    }
    let mut summary = RunSummary::default();
    let mut ran: HashSet<String> = HashSet::new();
    let mut last: Option<Shipped> = None;
    for source in &waves.waves {
        let mut wave = source.clone();
        match run_wave(env, &mut wave, &mut ran).await {
            Ok(shipped) => {
                env.mark(&wave.id, WaveState::Shipped);
                summary.shipped.push(wave.id.clone());
                last = Some(shipped);
            }
            Err(why) => {
                env.mark(&wave.id, WaveState::Failed);
                env.exec.error(format!("wave {} stopped the plan: {why}", wave.id)).await;
                summary.stopped = Some((wave.id.clone(), why));
                break;
            }
        }
    }
    if summary.stopped.is_none() && env.opts.ci.as_ref().is_some_and(|c| c.per_plan) {
        let sha = env.exec.head().await;
        let id = waves.waves.last().map_or("", |w| w.id.as_str());
        // The last shipped ref: the base after a merge, else the last integration branch, else the checkout's branch.
        let (git_ref, push) = match last {
            Some(shipped) => (shipped.git_ref, shipped.push_needed),
            None => (env.exec.branch().await, false),
        };
        if let Err(why) = ci_on(env, id, &git_ref, &sha, push).await {
            env.mark(id, WaveState::Failed);
            env.exec.error(format!("the plan's ci stopped the plan: {why}")).await;
            summary.stopped = Some((id.to_string(), why));
        }
    }
    for task in waves.waves.iter().flat_map(|w| &w.tasks).filter(|t| !ran.contains(*t)) {
        env.exec.aborted(task).await;
    }
    env.exec.status(String::new()).await;
    summary
}
