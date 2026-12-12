//! Live measurements on isolated copies of a declared task set.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use teff_gate::ask::{ScriptedUseCount, Use, judge_tier_counts, scripted_counts, scripted_use_counts, reset_scripted_counts};
use teff_gate::judge::JudgeMode;
use teff_provider::Registry;
use teff_store::{Db, Library, TeffHome};
use tokio::process::Command;

use crate::bench_record::{CheckResult, Outcome, Reason, RunFacts, classify, task_set_revision};
use crate::exec::ProcessOwner;
use crate::protocol::{Event, Op, PermissionMode};
use crate::session::{self, Approvals, BuilderFn, Prepared, SessionOptions};
use crate::stats::{self, CallFilter, Query, Scope, Source, Window};

pub use crate::bench_arms::Arm;

const TURN_TIMEOUT: Duration = Duration::from_secs(600);
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, thiserror::Error)]
pub enum BenchError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Engine(#[from] crate::engine::EngineError),
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
    #[error(transparent)]
    Stats(#[from] stats::StatsError),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveTask {
    pub name: String,
    pub project: String,
    pub prompt: String,
    pub check: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct LiveRow {
    pub task: String,
    pub arm: Arm,
    pub run: u32,
    pub success: bool,
    pub outcome: Outcome,
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub model_calls: u64,
    pub tool_calls: u64,
    pub narration_chars: u64,
    pub stripped_chars: u64,
    pub continued: u64,
    pub duplicate_reads: u64,
    pub failed_edits: u64,
    pub cut_replies: u64,
    pub cache_misses: u64,
    pub prefix_changes: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
    pub tool_bytes: u64,
    pub seconds: f64,
    pub scripted_questions: u64,
    pub scripted_unknown: u64,
    pub scripted_use_counts: Vec<(Use, ScriptedUseCount)>,
    pub unpriced_calls: u64,
    pub ttft_ms: Vec<u64>,
    pub roles: Vec<RoleUsage>,
    pub judge_tiers: JudgeCounts,
    /// The `Tools` row of the `/context` report, in tokens.
    pub tool_schema_tokens: u64,
    /// The fixed prefix of the `/context` report, in tokens.
    pub prefix_tokens: u64,
    /// The billed input of the first model request, in tokens.
    pub first_turn_tokens: u64,
    /// Why the run failed; `None` when no failure text was reported.
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RoleUsage {
    pub agent_type: String,
    pub model: String,
    pub tokens: u64,
    pub cost_usd: f64,
    pub unpriced_calls: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct JudgeCounts {
    pub remote: u64,
    pub scripted: u64,
    pub fallback: u64,
}

impl LiveRow {
    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    pub fn empty(task: &str, arm: Arm, run: u32, seconds: f64) -> Self {
        Self { task: task.into(), arm, run, success: false, outcome: Outcome::Unscored(Reason::SessionNotStarted), input: 0, output: 0, cache_read: 0,
            reasoning: 0, model_calls: 0, tool_calls: 0, narration_chars: 0, stripped_chars: 0,
            continued: 0, duplicate_reads: 0, failed_edits: 0, cut_replies: 0, cache_misses: 0, prefix_changes: 0,
            cache_write: 0, cost_usd: 0.0, tool_bytes: 0, seconds, scripted_questions: 0,
            scripted_unknown: 0, scripted_use_counts: Vec::new(), unpriced_calls: 0,
            ttft_ms: Vec::new(), roles: Vec::new(), judge_tiers: JudgeCounts::default(), failure: None,
            tool_schema_tokens: 0, prefix_tokens: 0, first_turn_tokens: 0 }
    }
}

struct RunGuard;
impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

struct JudgeArmHook {
    ask: Arc<teff_gate::ask::Asker>,
    consent: Arc<crate::judge_privacy::ConsentGate>,
    mode: JudgeMode,
    valid: bool,
}

impl crate::hooks::Hook for JudgeArmHook {
    fn name(&self) -> &str { "benchmark judge arm" }
    fn wants(&self, kind: crate::hooks::HookKind, _: Option<&str>) -> bool {
        kind == crate::hooks::HookKind::UserPrompt
    }
    fn run<'a>(&'a self, _: &'a crate::hooks::HookEvent) -> futures_util::future::BoxFuture<'a, crate::hooks::HookReply> {
        Box::pin(async move {
            self.ask.set_mode(if self.valid { self.mode.with_remote_consent(self.consent.consent()) }
                else { JudgeMode::Off });
            crate::hooks::HookReply::default()
        })
    }
}

/// The temporary copy and, once prepared, the library entry the run created for it.
pub(crate) struct ProjectCopy(pub(crate) PathBuf, Option<(TeffHome, String)>);
impl ProjectCopy {
    fn register(&mut self, p: &Prepared) {
        self.1 = Some((p.home.clone(), p.project.id.clone()));
    }

    pub(crate) async fn new(projects: &Path, task: &LiveTask) -> Result<Self, BenchError> {
        let rel = Path::new(&task.project);
        if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(BenchError::Invalid(format!("invalid project: {}", task.project)));
        }
        let base = fs::canonicalize(projects)?;
        let source = fs::canonicalize(base.join(rel))?;
        if !source.starts_with(&base) || !source.is_dir() {
            return Err(BenchError::Invalid("project must be a folder under projects".into()));
        }
        let copy = Self(std::env::temp_dir().join(format!("teff-live-{}", teff_store::new_id())), None);
        fs::create_dir(&copy.0)?;
        copy_dir(&source, &copy.0, 0)?;
        for args in [
            vec!["init", "--quiet"],
            vec!["add", "--all"],
            vec!["-c", "user.name=Benchmark", "-c", "user.email=bench@localhost", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=.git/hooks", "commit", "--quiet", "--allow-empty", "-m", "Benchmark fixture"],
        ] {
            let mut cmd = Command::new("git");
            cmd.args(args);
            if !command_ok(cmd, &copy.0).await? {
                return Err(BenchError::Invalid("could not initialise the benchmark repository".into()));
            }
        }
        Ok(copy)
    }
}
impl ProjectCopy {
    /// The registered entry, else the one a failed prepare left in the resolved home.
    fn entry(&mut self) -> Option<(TeffHome, String)> {
        self.1.take().or_else(|| {
            let home = TeffHome::resolve().ok()?;
            let id = teff_store::project::discover(&self.0).ok()?.id;
            home.library().join("index.db").exists().then_some((home, id))
        })
    }
}
impl Drop for ProjectCopy {
    fn drop(&mut self) {
        if let Some((home, id)) = self.entry() {
            match Library::open(&home) {
                Ok(library) => {
                    if matches!(library.get(&id), Ok(Some(_))) && let Err(e) = library.remove(&id) {
                        eprintln!("benchmark: the library entry {id} stays: {e}");
                    }
                }
                Err(e) => eprintln!("benchmark: the library entry {id} stays: {e}"),
            }
        }
        match fs::remove_dir_all(&self.0) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("benchmark: the copy {} stays: {e}", self.0.display());
            }
            _ => {}
        }
    }
}

fn copy_dir(source: &Path, dest: &Path, depth: usize) -> Result<(), BenchError> {
    if depth > 64 {
        return Err(BenchError::Invalid("project nesting exceeds 64 folders".into()));
    }
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" || name == ".env" || name.to_string_lossy().starts_with(".env.") {
            continue;
        }
        let kind = entry.file_type()?;
        let target = dest.join(name);
        if kind.is_symlink() {
            return Err(BenchError::Invalid(format!("fixture contains a symbolic link: {}", entry.path().display())));
        } else if kind.is_dir() {
            fs::create_dir(&target)?;
            copy_dir(&entry.path(), &target, depth + 1)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

pub(crate) async fn command_ok(mut cmd: Command, cwd: &Path) -> Result<bool, BenchError> {
    cmd.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit());
    let owner = ProcessOwner::new("live-benchmark")?;
    let mut child = owner.spawn(cmd)?;
    match tokio::time::timeout(CHECK_TIMEOUT, child.wait()).await {
        Ok(status) => Ok(status?.success()),
        Err(_) => {
            child.kill_tree().await;
            Ok(false)
        }
    }
}

pub(crate) fn check_command(check: &str, answer_file: &Path) -> Command {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", check]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", check]);
        c
    };
    cmd.env("TEFF_BENCH_ANSWER_FILE", answer_file);
    cmd
}

pub fn load_tasks(dir: &Path) -> Result<Vec<LiveTask>, BenchError> {
    let mut paths = fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>()?;
    paths.retain(|p| p.extension().is_some_and(|e| e == "toml"));
    paths.sort();
    let mut tasks = Vec::new();
    for path in paths {
        let task: LiveTask = toml::from_str(&fs::read_to_string(&path)?)
            .map_err(|e| BenchError::Invalid(format!("{}: {e}", path.display())))?;
        if [&task.name, &task.project, &task.prompt, &task.check].iter().any(|s| s.trim().is_empty())
            || tasks.iter().any(|t: &LiveTask| t.name == task.name)
        {
            return Err(BenchError::Invalid("tasks need nonempty fields and unique names".into()));
        }
        tasks.push(task);
    }
    if tasks.is_empty() {
        return Err(BenchError::Invalid("no live tasks found".into()));
    }
    Ok(tasks)
}

pub fn result_filename() -> String {
    format!("{}.md", chrono::Utc::now().format("%Y-%m-%d"))
}

/// `<UTC date>.md` in `dir`, or `<UTC date>-2.md`, `-3.md`, ... when that name is taken.
pub fn result_path(dir: &Path) -> PathBuf {
    let first = dir.join(result_filename());
    if !first.exists() {
        return first;
    }
    let stem = first.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (2..).map(|n| dir.join(format!("{stem}-{n}.md"))).find(|p| !p.exists()).expect("an unbounded range has a free name")
}

pub async fn live(tasks_dir: &Path, runs: u32, yes: bool, out: &Path) -> Result<Vec<LiveRow>, BenchError> {
    live_arms(tasks_dir, runs, yes, out, &Arm::ALL).await
}

pub async fn live_arms(tasks_dir: &Path, runs: u32, yes: bool, out: &Path, arms: &[Arm]) -> Result<Vec<LiveRow>, BenchError> {
    live_with(tasks_dir, runs, yes, out, arms, |root| Ok((session::prepare(root)?, None))).await
}

pub async fn live_with<F>(tasks_dir: &Path, runs: u32, yes: bool, out: &Path, arms: &[Arm], prepare: F) -> Result<Vec<LiveRow>, BenchError>
where
    F: FnMut(&Path) -> Result<(Prepared, Option<BuilderFn>), BenchError>,
{
    if runs == 0 || arms.is_empty() || arms.iter().enumerate().any(|(i, a)| arms[..i].contains(a)) {
        return Err(BenchError::Invalid("runs must be positive and arms nonempty and unique".into()));
    }
    live_options(tasks_dir, &LiveOptions {
        runs: Some(runs), yes, out: out.to_path_buf(), arms: arms.to_vec(),
        max_tasks: None, dry_run: false, resume: None, allow_unpriced: false,
    }, prepare).await
}

pub struct LiveOptions {
    pub runs: Option<u32>,
    pub allow_unpriced: bool,
    pub yes: bool,
    pub out: PathBuf,
    pub arms: Vec<Arm>,
    pub max_tasks: Option<usize>,
    pub dry_run: bool,
    pub resume: Option<PathBuf>,
}

// [SOT:bench:plan] Preview, limit, record and resume the ordered live run plan.
pub async fn live_options<F>(tasks_dir: &Path, opts: &LiveOptions, mut prepare: F) -> Result<Vec<LiveRow>, BenchError>
where
    F: FnMut(&Path) -> Result<(Prepared, Option<BuilderFn>), BenchError>,
{
    use crate::bench_resume::{self, Manifest, RowRecord};

    if opts.runs == Some(0) || opts.max_tasks == Some(0)
        || opts.arms.iter().enumerate().any(|(i, a)| opts.arms[..i].contains(a))
    {
        return Err(BenchError::Invalid("runs and max-tasks must be positive and arms unique".into()));
    }
    if opts.resume.is_some() && opts.max_tasks.is_some() {
        return Err(BenchError::Invalid("max-tasks conflicts with resume".into()));
    }
    RUNNING.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .map_err(|_| BenchError::Invalid("a live benchmark is already running".into()))?;
    let _running = RunGuard;
    let recorded = opts.resume.as_deref().map(bench_resume::load).transpose()?;
    let revision = task_set_revision(tasks_dir)?;
    if let Some(m) = &recorded {
        bench_resume::check_resume(m, &revision, &m.models)?;
        if (!opts.arms.is_empty() && opts.arms != m.arms) || opts.runs.is_some_and(|r| r != m.runs) {
            return Err(BenchError::Invalid(format!("resume refused: tasks, arms and runs come from the record (recorded {:?}, {:?}, {} runs)", m.tasks, m.arms, m.runs)));
        }
    }
    let mut tasks = load_tasks(tasks_dir)?;
    let total_tasks = tasks.len();
    if let Some(m) = &recorded {
        tasks = m.tasks.iter().map(|name| tasks.iter().find(|t| &t.name == name).cloned()
            .ok_or_else(|| BenchError::Invalid(format!("resume refused: the task set changed (missing task {name})"))))
            .collect::<Result<_, _>>()?;
    } else if let Some(limit) = opts.max_tasks {
        tasks.truncate(limit);
    }
    let names: Vec<_> = tasks.iter().map(|t| t.name.clone()).collect();
    let arms = recorded.as_ref().map_or_else(|| if opts.arms.is_empty() { Arm::ALL.to_vec() } else { opts.arms.clone() }, |m| m.arms.clone());
    let runs = recorded.as_ref().map_or(opts.runs.unwrap_or(3), |m| m.runs);
    let plan: Vec<_> = (0..tasks.len()).flat_map(|i| arms.iter().copied()
        .flat_map(move |arm| (1..=runs).map(move |run| (i, arm, run)))).collect();
    let mut rows: Vec<LiveRow> = recorded.as_ref().map_or_else(Vec::new, |m| m.rows.iter().cloned().map(Into::into).collect());
    rows.sort_by_key(|r| plan.iter().position(|&(i, arm, run)| names[i] == r.task && arm == r.arm && run == r.run));
    let pending: Vec<_> = plan.iter().copied().filter(|&(i, arm, run)| !rows.iter()
        .any(|r| r.task == names[i] && r.arm == arm && r.run == run && r.outcome.is_scored())).collect();
    if recorded.is_some() && pending.is_empty() {
        println!("Nothing to resume: every run has a verdict.");
        return Ok(rows);
    }
    let projects = tasks_dir.parent().ok_or_else(|| BenchError::Invalid("tasks folder needs a parent".into()))?.join("projects");
    let (first_copy, first) = prepare_copy(&projects, &tasks[0], &mut prepare).await?;
    let models = bench_resume::model_fingerprint(&role_lines(&first.0.settings.workflow), &first.0.settings.workflow);
    let mut metadata = if let Some(m) = &recorded {
        bench_resume::check_resume(m, &revision, &models)?;
        // The price and judge checks run here once; the recorded header already holds the configuration.
        configuration(&first.0, pending.len() as u64, &arms, opts.allow_unpriced)?;
        format!("{}\nResumed: {} runs rerun at {}\n", m.metadata, pending.len(), chrono::Utc::now().to_rfc3339())
    } else {
        let mut text = configuration(&first.0, plan.len() as u64, &arms, opts.allow_unpriced)?;
        let _ = writeln!(text, "Task set: {revision} ({} tasks: {})", tasks.len(), names.join(", "));
        if tasks.len() < total_tasks {
            let _ = writeln!(text, "Task limit: {} of {total_tasks}", tasks.len());
        }
        let _ = writeln!(text, "Runs per task and arm: {runs}");
        text
    };
    let mut first = if recorded.is_some() { drop((first_copy, first)); None } else { Some((first_copy, first)) };
    println!("{} tasks x {} arms x {runs} runs: {}", tasks.len(), arms.len(), arms.iter().map(|a| a.name()).collect::<Vec<_>>().join(", "));
    println!("{metadata}");
    if opts.dry_run {
        println!("{}", render_plan(&revision, &names, &arms, runs, recorded.as_ref().map(|_| pending.as_slice())));
        return Ok(Vec::new());
    }
    if !opts.yes {
        if recorded.is_some() { print!("Resume {} runs? [y/N] ", pending.len()); }
        else { print!("Run live benchmark? [y/N] "); }
        io::stdout().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Err(BenchError::Invalid("live benchmark cancelled".into()));
        }
    }
    let out = opts.resume.as_ref().map_or_else(|| opts.out.clone(), |p| p.with_extension("md"));
    let mut manifest = Manifest {
        format: 1, task_set: revision, tasks: names.clone(), arms, runs, models,
        metadata: metadata.clone(), rows: rows.iter().map(RowRecord::from).collect(),
    };
    write_results_for_runs(&out, &metadata, &rows, runs)?;
    bench_resume::save(&bench_resume::record_path(&out), &manifest)?;
    for (index, arm, run) in pending {
        let task = &tasks[index];
        let started = Instant::now();
        let setup = match first.take() {
            Some(first) => Ok(first),
            None => prepare_copy(&projects, task, &mut prepare).await,
        };
        let result = match setup {
            Ok((project, (prepared, builder))) => {
                run_one(task, arm, run, &project.0, prepared, builder, &mut metadata).await
            }
            Err(e) => Err(e),
        };
        let row = result.unwrap_or_else(|e| {
            eprintln!("{} / {} run {run}: unscored: {e}", task.name, arm.name());
            let mut row = LiveRow::empty(&task.name, arm, run, started.elapsed().as_secs_f64());
            row.outcome = Outcome::Unscored(Reason::SetupFailed);
            row.failure = Some(e.to_string());
            row
        });
        if let Some(old) = rows.iter_mut().find(|r| r.task == task.name && r.arm == arm && r.run == run) {
            *old = row;
        } else {
            rows.push(row);
        }
        rows.sort_by_key(|r| plan.iter().position(|&(i, arm, run)| names[i] == r.task && arm == r.arm && run == r.run));
        write_results_for_runs(&out, &metadata, &rows, runs)?;
        manifest.metadata = metadata.clone();
        manifest.rows = rows.iter().map(RowRecord::from).collect();
        bench_resume::save(&bench_resume::record_path(&out), &manifest)?;
    }
    Ok(rows)
}

pub fn render_plan(revision: &str, tasks: &[String], arms: &[Arm], runs: u32, pending: Option<&[(usize, Arm, u32)]>) -> String {
    let count = tasks.len() as u64 * arms.len() as u64 * u64::from(runs);
    let mut text = format!("Task set: {revision}\nTasks: {}\nArms: {}\n{} x {} x {runs} = {count} runs\n",
        tasks.join(", "), arms.iter().map(|a| a.name()).collect::<Vec<_>>().join(", "), tasks.len(), arms.len());
    for arm in arms {
        let _ = writeln!(text, "{}: {}", arm.name(), arm.describe());
    }
    let all = (0..tasks.len()).flat_map(|i| arms.iter().copied().flat_map(move |arm| (1..=runs).map(move |run| (i, arm, run))));
    let planned = pending.map_or(count, |p| p.len() as u64);
    let triples: Box<dyn Iterator<Item = (usize, Arm, u32)> + '_> = match pending {
        Some(p) => Box::new(p.iter().copied()),
        None => Box::new(all),
    };
    for (line, (i, arm, run)) in triples.take(200).enumerate() {
        let _ = writeln!(text, "{}  {}  {}  run {run}", line + 1, tasks[i], arm.name());
    }
    if planned > 200 { let _ = writeln!(text, "... and {} more", planned - 200); }
    text.push_str("Dry run: nothing was run and nothing was written.");
    text
}

type Setup = (ProjectCopy, (Prepared, Option<BuilderFn>));

async fn prepare_copy<F>(projects: &Path, task: &LiveTask, prepare: &mut F) -> Result<Setup, BenchError>
where
    F: FnMut(&Path) -> Result<(Prepared, Option<BuilderFn>), BenchError>,
{
    let mut copy = ProjectCopy::new(projects, task).await?;
    let prepared = prepare(&copy.0)?;
    copy.register(&prepared.0);
    Ok((copy, prepared))
}

fn role_lines(wf: &crate::config::Workflow) -> String {
    let mut text = String::new();
    for role in [crate::config::Role::Orchestrator, crate::config::Role::Worker, crate::config::Role::Implementor, crate::config::Role::Reviewer, crate::config::Role::Utility] {
        if let Ok(models) = wf.models_for(role) {
            let _ = writeln!(text, "{role} -> {}", models.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
        }
    }
    text
}

fn start_prices(p: &Prepared, arms: &[Arm], allow_unpriced: bool) -> Result<(f64, Vec<String>), BenchError> {
    use crate::config::Role;

    let wf = &p.settings.workflow;
    if wf.models_for(Role::Worker).is_err() && wf.models_for(Role::Implementor).is_err() {
        return Err(BenchError::Invalid("live benchmark needs a configured worker or implementor model".into()));
    }
    if arms.contains(&Arm::JudgeRemote) && (wf.judge_models().is_empty() || !p.settings.config.judge.any_consent()) {
        return Err(BenchError::Invalid("judge-remote requires a configured roles.judge model and judge.consent.google or judge.consent.jev".into()));
    }
    let registry = Registry::load(&p.home.cache(), &crate::providers::provider_settings(&p.settings.config))
        .map_err(|e| BenchError::Invalid(e.to_string()))?;
    let mut maximum = 0.0_f64;
    let mut missing = Vec::new();
    let mut models: Vec<_> = [Role::Orchestrator, Role::Worker, Role::Implementor, Role::Reviewer, Role::Utility]
        .into_iter().filter_map(|role| wf.models_for(role).ok()).flatten().collect();
    let judge = &p.settings.config.judge;
    if arms.iter().any(|arm| *arm == Arm::JudgeRemote || (*arm != Arm::JudgeOff
        && judge.any_consent() && matches!(judge.mode, JudgeMode::Auto | JudgeMode::Remote))) {
        models.extend(wf.judge_models());
    }
    for model in models {
        if let Some(price) = registry.model(&model.provider, &model.model).and_then(|m| m.price) {
            maximum = maximum.max((20_000.0 * price.input + 2_000.0 * price.output) / 1_000_000.0);
        } else {
            missing.push(model.to_string());
        }
    }
    missing.sort();
    missing.dedup();
    if !missing.is_empty() && !allow_unpriced {
        return Err(BenchError::Invalid(format!("unpriced bench models: {}; use --allow-unpriced to proceed", missing.join(", "))));
    }
    Ok((maximum, missing))
}

fn configuration(p: &Prepared, count: u64, arms: &[Arm], allow_unpriced: bool) -> Result<String, BenchError> {
    let (maximum, missing) = start_prices(p, arms, allow_unpriced)?;
    let mut text = format!("Machine: {} / {} / {} threads\n", std::env::consts::OS, std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(1, |n| n.get()));
    text.push_str(&role_lines(&p.settings.workflow));
    if !p.settings.workflow.judge_models().is_empty() {
        let _ = writeln!(text, "judge -> {}", p.settings.workflow.judge_models().iter().map(ToString::to_string).collect::<Vec<_>>().join(", "));
    }
    if !missing.is_empty() {
        let _ = writeln!(text, "Unpriced models allowed: {}. Catalogue-price estimate: priced portion ${:.6}.", missing.join(", "), maximum * count as f64);
    } else {
        let _ = writeln!(text, "Catalogue-price estimate: ${:.6}.", maximum * count as f64);
    }
    text.push_str("Estimate assumes 20,000 input + 2,000 output tokens per task/arm/run at the highest configured price; it is not a spending cap.\n");
    Ok(text)
}

async fn run_one(task: &LiveTask, arm: Arm, run: u32, root: &Path, mut p: Prepared, builder: Option<BuilderFn>, metadata: &mut String) -> Result<LiveRow, BenchError> {
    let start = Instant::now();
    // A bench measures teff's skill set, so the session never reads the user's own skill folders.
    p.home = p.home.without_user_home();
    arm.patch(&mut p.settings.workflow);
    arm.patch_harness(&mut p.settings.config.harness);
    arm.patch_config(&mut p.settings.config);
    match arm {
        Arm::JudgeOff => p.settings.config.judge.mode = JudgeMode::Off,
        Arm::JudgeRemote => p.settings.config.judge.mode = JudgeMode::Remote,
        _ => {}
    }
    let builder = if matches!(arm, Arm::JudgeOff | Arm::JudgeRemote) {
        let mode = p.settings.config.judge.mode;
        Some(Box::new(move |b: &mut crate::engine::EngineBuilder| {
            if let Some(builder) = builder { builder(b); }
            if let (Some(ask), Some(consent)) = (b.get::<teff_gate::ask::Asker>(), b.get::<crate::judge_privacy::ConsentGate>()) {
                let valid = b.get::<crate::judge_privacy::RegexRedactor>().is_some();
                b.hook(Arc::new(JudgeArmHook { ask, consent, mode, valid }));
            }
        }) as BuilderFn)
    } else { builder };
    let db = Arc::new(Db::open(&p.folder.join("teff.db"))?);
    let (mut front, handle) = session::open(p, SessionOptions {
        approvals: Approvals::DenyAll, mode: Some(PermissionMode::Auto), builder, ..Default::default()
    })?;
    // Questions asked while the session opened (the warm-up) are not the task's.
    reset_scripted_counts();
    let mut id = None;
    let mut answer = String::new();
    let mut ended = false;
    let mut errored = false;
    let mut session_ended = false;
    let mut failure: Option<String> = None;
    let mut turn_error = None;
    let mut cut_replies = 0;
    let mut payload = (0_u64, 0_u64);
    let turn = tokio::time::timeout(TURN_TIMEOUT, async {
        let mut auto = false;
        let mut sent = false;
        let mut asked_context = false;
        while let Some(event) = front.events.recv().await {
            match event {
                Event::SessionStarted { session, mode, .. } => {
                    id = Some(session);
                    auto = mode == PermissionMode::Auto;
                }
                Event::ContextReport { report } => payload = crate::bench_payload::from_report(&report),
                Event::ModeChanged { mode } => auto = mode == PermissionMode::Auto,
                Event::Text { text, .. } => {
                    if answer.len() + text.len() <= 1_000_000 { answer.push_str(&text); }
                }
                Event::Error { message } => {
                    eprintln!("{} / {}: {message}", task.name, arm.name());
                    errored = true;
                    if !sent {
                        failure = Some(message);
                        break;
                    }
                    turn_error.get_or_insert(message);
                }
                Event::TurnEnded { .. } => { ended = true; break; }
                Event::Status { verb, .. } if verb == "cut" => cut_replies += 1,
                Event::SessionEnded => { session_ended = true; break; }
                _ => {}
            }
            if id.is_some() && auto && !asked_context {
                front.ops.send(Op::SlashCommand { name: "context".into(), args: String::new() }).await
                    .map_err(|_| BenchError::Invalid("session closed before context".into()))?;
                asked_context = true;
            }
            if id.is_some() && auto && !sent {
                front.ops.send(Op::UserPrompt { text: task.prompt.clone(), images: Vec::new() }).await
                    .map_err(|_| BenchError::Invalid("session closed before prompt".into()))?;
                sent = true;
            }
        }
        Ok::<_, BenchError>(())
    }).await;
    let mut facts = RunFacts {
        setup_failed: failure.is_some(), session_started: id.is_some(), timed_out: turn.is_err(),
        turn_error: errored || matches!(turn, Ok(Err(_))), turn_ended: ended, ..Default::default()
    };
    match &turn {
        Err(_) => {
            let _ = front.ops.send(Op::Interrupt).await;
            failure.get_or_insert(format!("turn exceeded {} seconds", TURN_TIMEOUT.as_secs()));
        }
        Ok(Err(e)) => { failure.get_or_insert(e.to_string()); }
        Ok(Ok(())) => {}
    }
    let _ = front.ops.send(Op::Shutdown).await;
    // [SOT:bench:shutdown-wait] SessionEnded completes the event wait even while a sender is retained.
    let stopped = tokio::time::timeout(STOP_TIMEOUT, async {
        if !session_ended {
            loop {
                let Some(event) = front.events.recv().await else { break };
                if matches!(event, Event::SessionEnded) { break; }
            }
        }
        handle.wait().await
    }).await;
    drop(front);
    facts.shutdown_timed_out = !matches!(stopped, Ok(Ok(_)));
    match stopped {
        Err(_) => { failure.get_or_insert("session shutdown timed out".into()); }
        Ok(Err(e)) => { failure.get_or_insert(e.to_string()); }
        Ok(Ok(_)) => {}
    }
    let mut row = LiveRow::empty(&task.name, arm, run, 0.0);
    (row.tool_schema_tokens, row.prefix_tokens) = payload;
    row.cut_replies = cut_replies;
    for (_, counts) in judge_tier_counts() {
        row.judge_tiers.remote += counts.remote;
        row.judge_tiers.scripted += counts.scripted;
        row.judge_tiers.fallback += counts.fallback;
    }
    let Some(id) = id else {
        row.outcome = classify(&facts);
        row.failure = Some(failure.unwrap_or_else(|| "session did not start".into()));
        row.seconds = start.elapsed().as_secs_f64();
        return Ok(row);
    };
    (row.scripted_questions, row.scripted_unknown) = scripted_counts();
    row.scripted_use_counts = scripted_use_counts();
    if failure.is_none() {
        let answer_file = root.join(".git").join("teff-bench-answer.txt");
        let checked = match fs::write(&answer_file, &answer) {
            Ok(()) => command_ok(check_command(&task.check, &answer_file), root).await,
            Err(e) => Err(e.into()),
        };
        match checked {
            Ok(passed) => facts.check = Some(if passed { CheckResult::Passed } else { CheckResult::Failed }),
            Err(e) => {
                facts.check = Some(CheckResult::NotRun);
                failure = Some(format!("check failed to run: {e}"));
            }
        }
    }
    row.outcome = classify(&facts);
    row.success = row.outcome == Outcome::Passed;
    if !row.success { failure = failure.or(turn_error); }
    if row.outcome == Outcome::Failed { failure.get_or_insert("check exited with a failure status".into()); }
    row.failure = failure;
    db.flush()?;
    let sources = [Source { project: task.project.clone(), db: db.clone(), settings: None }];
    let calls = stats::calls(&sources, &Query { scope: Scope::Session(id.clone()), window: Window::All, now: std::time::SystemTime::now() }, &CallFilter::All, usize::MAX)?;
    let first_turn: Vec<(i64, u64)> = calls.iter()
        .map(|call| (call.at_ms, (call.input.max(0) + call.cache_read.max(0) + call.cache_write.max(0)) as u64)).collect();
    row.first_turn_tokens = crate::bench_payload::first_turn(&first_turn);
    for call in calls {
        row.model_calls += 1 + call.retries.max(0) as u64;
        row.input += call.input.max(0) as u64;
        row.output += call.output.max(0) as u64;
        row.reasoning += call.reasoning.max(0) as u64;
        row.cache_misses += u64::from(call.cache_miss.is_some());
        row.cache_read += call.cache_read.max(0) as u64;
        row.cache_write += call.cache_write.max(0) as u64;
        if let Some(cost) = call.cost_usd { row.cost_usd += cost; } else { row.unpriced_calls += 1; }
        if let Some(ms) = call.ttft_ms.filter(|ms| *ms >= 0) { row.ttft_ms.push(ms as u64); }
        let agent_type = call.agent.as_deref().unwrap_or("unknown");
        let model_id = format!("{}/{}", call.provider, call.model);
        let role = match row.roles.iter().position(|role| role.agent_type == agent_type && role.model == model_id) {
            Some(i) => &mut row.roles[i],
            None => {
                row.roles.push(RoleUsage { agent_type: agent_type.into(), model: model_id, ..Default::default() });
                row.roles.last_mut().expect("role just inserted")
            }
        };
        role.tokens += (call.input.max(0) + call.output.max(0) + call.cache_read.max(0) + call.cache_write.max(0)) as u64;
        if let Some(cost) = call.cost_usd { role.cost_usd += cost; } else { role.unpriced_calls += 1; }
        let model = format!("Observed {} -> {}/{}\n", call.agent.as_deref().unwrap_or("unknown"), call.provider, call.model);
        if !metadata.contains(&model) { metadata.push_str(&model); }
    }
    row.tool_bytes = db.read(|c| {
        Ok(c.query_row("WITH RECURSIVE family(id) AS (SELECT ?1 UNION SELECT s.id FROM sessions s JOIN family f ON s.parent_id = f.id)
            SELECT coalesce(sum(coalesce(bytes_after, bytes_before, 0)), 0) FROM turn_facts WHERE kind = 'tool' AND session_id IN (SELECT id FROM family)", [&id.0], |r| r.get::<_, i64>(0))?.max(0) as u64)
    })?;
    let keys = ["model_calls", "tool_calls", "narration_chars", "stripped_chars", "continued", "duplicate_reads", "failed_edits"];
    let totals = db.read(|c| {
        let mut stmt = c.prepare("WITH RECURSIVE family(id) AS (SELECT ?1 UNION SELECT s.id FROM sessions s JOIN family f ON s.parent_id = f.id)
            SELECT detail FROM turn_facts WHERE kind = 'turn' AND session_id IN (SELECT id FROM family)")?;
        let mut totals = [0_u64; 7];
        for detail in stmt.query_map([&id.0], |r| r.get::<_, Option<String>>(0))? {
            if let Some(value) = detail?.and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) {
                for (total, key) in totals.iter_mut().zip(keys) {
                    *total = total.saturating_add(value[key].as_u64().unwrap_or(0));
                }
            }
        }
        Ok(totals)
    }).unwrap_or([0; 7]);
    [_, row.tool_calls, row.narration_chars, row.stripped_chars, row.continued, row.duplicate_reads, row.failed_edits] = totals;
    row.prefix_changes = crate::trace::state::turn_states(&db, &id)
        .map(|states| crate::trace::state::prefix_changes(&states).len() as u64).unwrap_or(0);
    row.seconds = start.elapsed().as_secs_f64();
    Ok(row)
}

pub fn write_results(out: &Path, metadata: &str, rows: &[LiveRow]) -> Result<(), BenchError> {
    write_results_for_runs(out, metadata, rows, rows.iter().map(|r| r.run).max().unwrap_or(0))
}

fn median_ms(mut samples: Vec<u64>) -> String {
    if samples.is_empty() { return "n/a".into(); }
    samples.sort_unstable();
    let mid = samples.len() / 2;
    let median = if samples.len().is_multiple_of(2) {
        (samples[mid - 1] as f64 + samples[mid] as f64) / 2.0
    } else { samples[mid] as f64 };
    format!("{median:.1}")
}

// [SOT:bench:repeat] Report every measured attempt with the planned repeat count and usage spread.
fn write_results_for_runs(out: &Path, metadata: &str, rows: &[LiveRow], runs: u32) -> Result<(), BenchError> {
    let mut text = format!("# Live benchmark\n\nMeasured on this task set at {}.\n\n{}\n\n", chrono::Utc::now().to_rfc3339(), metadata.replace('\n', "  \n"));
    for arm in Arm::EVERY.into_iter().filter(|arm| rows.iter().any(|row| row.arm == *arm)) {
        let mut harness = crate::config::Harness::default();
        arm.patch_harness(&mut harness);
        let _ = writeln!(text, "{} harness overlay: `{}`\n", arm.name(), harness.overrides());
    }
    text.push_str("Tokens include uncached input, output, cache reads and cache writes. Cost sums recorded usage; unpriced calls are excluded and marked. Success requires a completed turn and a passing check. A run without a verdict is unscored: setup failed, session not started, turn timeout, turn error, session ended early, shutdown timeout, or check not run. It keeps its usage and failure text in its row and is excluded from rates, totals and deltas except Spend USD, which includes every run. A check that exits non-zero or times out is failed and scored.\n\n");
    if runs == 1 { text.push_str("single run, not quotable\n\n"); }
    text.push_str("| Task | Arm | Run | Outcome | Input | Output | Cache read | Cache write | Cost USD | Tool bytes | Seconds | Scripted questions | Scripted unknown | Unpriced calls | Failure | TTFT median ms | Model requests | Tool calls | Judge remote | Judge scripted | Judge fallback |\n|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|\n");
    for r in rows {
        let failure: String = r.failure.as_deref().unwrap_or("").chars().take(200).collect();
        let _ = writeln!(text, "| {} | {} | {} | {} | {} | {} | {} | {} | {:.6} | {} | {:.3} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |", r.task.replace(['|', '\n', '\r'], " "), r.arm.name(), r.run, r.outcome.label(), r.input, r.output, r.cache_read, r.cache_write, r.cost_usd, r.tool_bytes, r.seconds, r.scripted_questions, r.scripted_unknown, r.unpriced_calls, failure.replace(['|', '\n', '\r'], " "), median_ms(r.ttft_ms.clone()), r.model_calls, r.tool_calls, r.judge_tiers.remote, r.judge_tiers.scripted, r.judge_tiers.fallback);
    }
    text.push_str("\nRepeat summary (all measured attempts, including unscored runs). Pass-all-runs requires every planned run to pass. Tokens mean and min-max use recorded attempts; TTFT median pools usage_log.ttft_ms samples. Cost per success divides all spend by passes and is unavailable with unpriced calls.\n\n| Task | Arm | Pass count | Pass-all-runs | Tokens mean | Tokens min-max | Wall seconds | TTFT median ms | Model requests | Tool calls | Unpriced calls | Cost per success USD |\n|---|---|---|---|---:|---|---:|---:|---:|---:|---:|---:|\n");
    for arm in Arm::EVERY {
        let mut tasks: BTreeMap<&str, Vec<&LiveRow>> = BTreeMap::new();
        for row in rows.iter().filter(|r| r.arm == arm) { tasks.entry(&row.task).or_default().push(row); }
        for (task, group) in tasks {
            let passes = group.iter().filter(|r| r.outcome == Outcome::Passed).count();
            let tokens: Vec<_> = group.iter().map(|r| r.tokens()).collect();
            let unpriced: u64 = group.iter().map(|r| r.unpriced_calls).sum();
            let cost = if unpriced > 0 { "n/a (unpriced calls)".into() } else if passes == 0 { "n/a".into() }
                else { format!("{:.6}", group.iter().map(|r| r.cost_usd).sum::<f64>() / passes as f64) };
            let _ = writeln!(text, "| {} | {} | {passes} of {runs} | {} | {:.2} | {}-{} | {:.3} | {} | {} | {} | {unpriced} | {cost} |",
                task.replace(['|', '\n', '\r'], " "), arm.name(), passes == runs as usize && group.len() == runs as usize,
                tokens.iter().sum::<u64>() as f64 / group.len() as f64, tokens.iter().min().unwrap(), tokens.iter().max().unwrap(),
                group.iter().map(|r| r.seconds).sum::<f64>(), median_ms(group.iter().flat_map(|r| r.ttft_ms.iter().copied()).collect()),
                group.iter().map(|r| r.model_calls).sum::<u64>(), group.iter().map(|r| r.tool_calls).sum::<u64>());
        }
    }
    // [SOT:store:role-column] Bench totals per role come from `usage_log.role`, read through stats.
    text.push_str("\nPer-role usage (all runs, grouped by usage_log.role)\n\n| Arm | Role | Model | Tokens | Cost USD | Unpriced calls |\n|---|---|---|---:|---:|---:|\n");
    for arm in Arm::EVERY {
        let mut roles: BTreeMap<(&str, &str), (u64, f64, u64)> = BTreeMap::new();
        for role in rows.iter().filter(|r| r.arm == arm).flat_map(|r| &r.roles) {
            let total = roles.entry((&role.agent_type, &role.model)).or_default();
            total.0 += role.tokens;
            total.1 += role.cost_usd;
            total.2 += role.unpriced_calls;
        }
        for ((role, model), (tokens, cost, unpriced)) in roles {
            let _ = writeln!(text, "| {} | {} | {} | {tokens} | {cost:.6} | {unpriced} |", arm.name(),
                role.replace(['|', '\n', '\r'], " "), model.replace(['|', '\n', '\r'], " "));
        }
    }
    text.push_str("\nArm totals\n\n| Arm | Runs | Scored | Unscored | Successes | Success rate | Tokens | Spend USD | Cost USD | Tool bytes | Seconds | Scripted questions | Scripted unknown | Unpriced calls |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for arm in Arm::EVERY {
        let group: Vec<_> = rows.iter().filter(|r| r.arm == arm).collect();
        if group.is_empty() { continue; }
        let scored: Vec<_> = group.iter().copied().filter(|r| r.outcome.is_scored()).collect();
        let successes = scored.iter().filter(|r| r.success).count();
        let rate = if scored.is_empty() { "n/a".into() } else { format!("{:.1}%", successes as f64 * 100.0 / scored.len() as f64) };
        let _ = writeln!(text, "| {} | {} | {} | {} | {} | {rate} | {} | {:.6} | {:.6} | {} | {:.3} | {} | {} | {} |", arm.name(), group.len(), scored.len(), group.len() - scored.len(), successes, scored.iter().map(|r| r.tokens()).sum::<u64>(), group.iter().map(|r| r.cost_usd).sum::<f64>(), scored.iter().fold(0.0, |sum, r| sum + r.cost_usd), scored.iter().map(|r| r.tool_bytes).sum::<u64>(), scored.iter().fold(0.0, |sum, r| sum + r.seconds), scored.iter().map(|r| r.scripted_questions).sum::<u64>(), scored.iter().map(|r| r.scripted_unknown).sum::<u64>(), scored.iter().map(|r| r.unpriced_calls).sum::<u64>());
    }
    let samples: Vec<crate::bench_summary::Sample> = rows.iter().map(crate::bench_summary::Sample::from).collect();
    let block = crate::bench_summary::render(&samples);
    if !block.is_empty() { text.push('\n'); text.push_str(&block); }
    let payload = crate::bench_payload::render(rows);
    if !payload.is_empty() { text.push('\n'); text.push_str(&payload); }
    // [SOT:bench:efficiency] Sum output-efficiency counters over scored runs only.
    text.push_str("\nOutput efficiency (scored runs)\n\n| Arm | Output | Reasoning | Narration chars | Stripped chars | Continued | Cut replies | Model calls | Tool calls | Cache misses | Prefix changes | Duplicate reads | Failed edits |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for arm in Arm::EVERY {
        if !rows.iter().any(|r| r.arm == arm) { continue; }
        let mut sums = [0_u64; 12];
        for r in rows.iter().filter(|r| r.arm == arm && r.outcome.is_scored()) {
            for (sum, value) in sums.iter_mut().zip([r.output, r.reasoning, r.narration_chars, r.stripped_chars, r.continued, r.cut_replies, r.model_calls, r.tool_calls, r.cache_misses, r.prefix_changes, r.duplicate_reads, r.failed_edits]) {
                *sum = sum.saturating_add(value);
            }
        }
        let _ = writeln!(text, "| {} | {} |", arm.name(), sums.map(|n| n.to_string()).join(" | "));
    }
    let mut per_use = String::new();
    for arm in Arm::EVERY {
        let mut totals: BTreeMap<Use, ScriptedUseCount> = BTreeMap::new();
        for (use_, count) in rows.iter().filter(|r| r.arm == arm && r.outcome.is_scored()).flat_map(|r| &r.scripted_use_counts) {
            *totals.entry(*use_).or_default() += *count;
        }
        for (use_, count) in totals {
            if count.questions != 0 {
                let _ = writeln!(per_use, "| {} | {use_:?} | {} | {} | {} |", arm.name(), count.questions, count.unknown, count.skipped);
            }
        }
    }
    if per_use.is_empty() {
        text.push_str("\nScripted per use: none counted.\n");
    } else {
        text.push_str("\nScripted per use\n\n| Arm | Use | Questions | Unknown | Skipped |\n|---|---|---:|---:|---:|\n");
        text.push_str(&per_use);
    }
    text.push_str("\nDeltas against Baseline, measured on this task set (arm minus Baseline, matched task/run pairs). Pairs with either run unscored are excluded. A negative token delta uses fewer tokens.\n\n| Arm | Pairs | Excluded pairs | Token delta | Output token delta | Tokens per session delta | Cost delta USD | Success delta (percentage points) |\n|---|---:|---:|---:|---:|---:|---:|---:|\n");
    for arm in Arm::EVERY.into_iter().filter(|a| *a != Arm::Baseline && rows.iter().any(|r| r.arm == *a)) {
        let matched: Vec<_> = rows.iter().filter(|r| r.arm == arm).filter_map(|r| rows.iter().find(|b| b.arm == Arm::Baseline && b.task == r.task && b.run == r.run).map(|b| (r, b))).collect();
        let pairs: Vec<_> = matched.iter().copied().filter(|(a, b)| a.outcome.is_scored() && b.outcome.is_scored()).collect();
        let excluded = matched.len() - pairs.len();
        if pairs.is_empty() {
            let _ = writeln!(text, "| {} | 0 | {excluded} | n/a | n/a | n/a | n/a | n/a |", arm.name());
            continue;
        }
        let tokens: i128 = pairs.iter().map(|(a, b)| i128::from(a.tokens()) - i128::from(b.tokens())).sum();
        let output: i128 = pairs.iter().map(|(a, b)| i128::from(a.output) - i128::from(b.output)).sum();
        let cost: f64 = pairs.iter().map(|(a, b)| a.cost_usd - b.cost_usd).sum();
        let success: i64 = pairs.iter().map(|(a, b)| i64::from(a.success) - i64::from(b.success)).sum();
        let cost = if pairs.iter().any(|(a, b)| a.unpriced_calls + b.unpriced_calls > 0) { "n/a (unpriced calls)".into() } else { format!("{cost:+.6}") };
        let _ = writeln!(text, "| {} | {} | {excluded} | {tokens:+} | {output:+} | {:+.2} | {cost} | {:+.2} |", arm.name(), pairs.len(), tokens as f64 / pairs.len() as f64, success as f64 * 100.0 / pairs.len() as f64);
    }
    text.push_str("\nArms that change configuration (keep-narration, no-narration-budget, no-output-caps, tight-caps, output-off, effort-low) differ from Baseline in one setting each; read a delta as that setting's effect on this task set. The output-off arm combines the narration, budget and caps patches; caps and effort patches cover all five roles.\n");
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) { fs::create_dir_all(parent)?; }
    fs::write(out, text)?;
    Ok(())
}
