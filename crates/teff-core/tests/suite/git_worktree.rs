//! Per-unit worktrees (22/06): add, merge `--no-ff`, conflict recovery, prune, the wave run's hooks and the tool root.

use crate::commands_common;
use crate::workflow_kit as kit;
use crate::loop_common;
use crate::tools_common;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commands_common::Env;
use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::config::Git as GitCfg;
use teff_core::config::WavesCfg;
use teff_core::git::waves::{ShipMode, WaveGit, WaveRefs};
use teff_core::git::worktree::{self, MergeOutcome, UnitVars, UnitWorktree};
use teff_core::git::{Git, GitError};
use teff_core::protocol::{SessionId, ToolStatus};
use teff_core::tool;
use teff_core::workflow::TaskReport;
use teff_core::workflow::waves::gate::GateCommands;
use teff_core::workflow::waves::run::{CheckResult, WaveEnv, WaveExec, WaveGitOps, WaveOpts, WaveReview, run_waves};
use teff_core::workflow::waves::{Wave, plan_waves};
use teff_gate::plan::{Plan, TaskPlan};

const LIMIT: Duration = Duration::from_secs(60);

async fn bounded<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, f).await.expect("timed out")
}

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// A repository on `main` with one commit, local identity and `core.autocrlf false`; `None` when git cannot run here.
fn repo() -> Option<(Env, Git)> {
    let env = Env::new();
    let output = match Command::new("git").arg("-C").arg(&env.root).args(["init", "-b", "main"]).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skip: git absent");
            return None;
        }
        Err(e) => panic!("git init: {e}"),
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if ["(NULL)", "1326", "denied", "Permission denied"].iter().any(|s| error.contains(s)) {
            eprintln!("default taken: git tests not run in sandbox: {error}");
            return None;
        }
        panic!("git init: {error}");
    }
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
    ] {
        git(&env.root, &["config", key, value]);
    }
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git(&env.root, &["add", "initial.rs"]);
    git(&env.root, &["commit", "-m", "chore: initial"]);
    let handle = Git::open(&env.root, &env.project()).expect("a git project");
    Some((env, handle))
}

/// The worktree folder, beside the project and with a space in its name.
fn dir_of(env: &Env) -> PathBuf {
    env.tmp.path().join("work trees")
}

/// The integration branch `integ/p1-W1`, checked out in the main tree.
fn integ(env: &Env) -> String {
    git(&env.root, &["switch", "-c", "integ/p1-W1", "main"]);
    "integ/p1-W1".into()
}

async fn unit(handle: &Git, dir: &Path, name: &str, integ: &str) -> UnitWorktree {
    bounded(worktree::add(handle, &dir.join(format!("p1-W1-{name}")), &format!("u/W1/{name}"), integ)).await.unwrap()
}

/// Writes `file` in the worktree and commits it there.
fn commit_in(wt: &UnitWorktree, file: &str, text: &str) {
    std::fs::write(wt.path.join(file), text).unwrap();
    git(&wt.path, &["add", "--", file]);
    git(&wt.path, &["commit", "-m", &format!("feat: write {file}")]);
}

fn exists(root: &Path, branch: &str) -> bool {
    raw(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).status.success()
}

#[tokio::test]
async fn two_tasks_work_apart_and_merge_into_the_integration_branch() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let one = unit(&handle, &dir, "T1", &integ).await;
    let two = unit(&handle, &dir, "T2", &integ).await;
    assert_eq!(one.branch, "u/W1/T1");
    assert!(one.path.join("initial.rs").exists() && two.path.join("initial.rs").exists());

    // Each task writes in its own tree; the main tree sees neither file yet.
    commit_in(&one, "a.rs", "a\n");
    commit_in(&two, "b.rs", "b\n");
    assert!(!env.root.join("a.rs").exists() && !env.root.join("b.rs").exists());
    assert!(!two.path.join("a.rs").exists(), "a worktree does not see another unit's file");

    for wt in [&one, &two] {
        assert_eq!(bounded(worktree::merge(&handle, wt, &integ)).await.unwrap(), MergeOutcome::Merged);
    }
    assert_eq!(git(&env.root, &["branch", "--show-current"]), integ);
    assert!(env.root.join("a.rs").exists() && env.root.join("b.rs").exists());
    assert_eq!(git(&env.root, &["rev-list", "--merges", "--count", "HEAD"]), "2", "each unit is a --no-ff merge commit");
    assert_eq!(git(&env.root, &["rev-list", "--parents", "-n", "1", "HEAD"]).split_whitespace().count() - 1, 2);
    assert_eq!(git(&env.root, &["log", "-1", "--format=%s"]), "chore: merge u/W1/T2");

    for wt in [&one, &two] {
        bounded(worktree::remove(&handle, wt)).await.unwrap();
        assert!(!wt.path.exists(), "{}", wt.path.display());
        assert!(!exists(&env.root, &wt.branch), "the merged unit branch goes with its worktree");
    }
    assert!(bounded(worktree::list(&handle, &dir)).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_merge_conflict_aborts_returns_to_the_integration_branch_and_keeps_the_worktree() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let one = unit(&handle, &dir, "T1", &integ).await;
    let two = unit(&handle, &dir, "T2", &integ).await;
    commit_in(&one, "initial.rs", "one\n");
    commit_in(&two, "initial.rs", "two\n");

    assert_eq!(bounded(worktree::merge(&handle, &one, &integ)).await.unwrap(), MergeOutcome::Merged);
    let out = bounded(worktree::merge(&handle, &two, &integ)).await.unwrap();
    assert_eq!(out, MergeOutcome::Conflict(vec!["initial.rs".into()]));

    assert_eq!(git(&env.root, &["branch", "--show-current"]), integ, "back on the integration branch");
    assert_eq!(git(&env.root, &["status", "--porcelain"]), "", "the half merge is gone");
    assert!(!Path::new(&git(&env.root, &["rev-parse", "--absolute-git-dir"])).join("MERGE_HEAD").exists());
    assert_eq!(std::fs::read_to_string(env.root.join("initial.rs")).unwrap(), "one\n");
    assert!(two.path.join("initial.rs").exists() && exists(&env.root, "u/W1/T2"), "the worktree and branch stay for inspection");
    let left = bounded(worktree::list(&handle, &dir)).await.unwrap();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().any(|w| w.branch == "u/W1/T2"));
}

#[tokio::test]
async fn prune_removes_a_failed_tasks_dirty_worktree_and_only_those_under_the_folder() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let failed = unit(&handle, &dir, "T1", &integ).await;
    std::fs::write(failed.path.join("half.rs"), "half done\n").unwrap();
    // A worktree outside the folder is not the task runner's to prune.
    let elsewhere = env.tmp.path().join("elsewhere");
    git(&env.root, &["worktree", "add", &elsewhere.to_string_lossy(), "-b", "other", &integ]);

    assert!(bounded(worktree::remove(&handle, &failed)).await.is_err(), "a plain remove refuses a dirty tree");
    assert!(failed.path.exists());
    let left = bounded(worktree::list(&handle, &dir)).await.unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].branch, "u/W1/T1");

    bounded(worktree::discard(&handle, &left[0])).await.unwrap();
    assert!(!failed.path.exists());
    assert!(bounded(worktree::list(&handle, &dir)).await.unwrap().is_empty());
    assert!(elsewhere.exists(), "prune leaves worktrees outside the folder");
    assert!(!exists(&env.root, "u/W1/T1"), "discard deletes the failed unit's branch with its worktree");
    assert!(exists(&env.root, "other"), "and only that branch");
}

#[tokio::test]
async fn a_unit_can_start_again_after_its_worktree_was_discarded() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let first = unit(&handle, &dir, "T1", &integ).await;
    commit_in(&first, "half.rs", "half done
");
    bounded(worktree::discard(&handle, &first)).await.unwrap();
    assert!(!first.path.exists() && !exists(&env.root, "u/W1/T1"));

    let again = unit(&handle, &dir, "T1", &integ).await;
    assert_eq!(again.branch, "u/W1/T1");
    assert!(!again.path.join("half.rs").exists(), "the new branch starts from the integration branch");
}

#[tokio::test]
async fn discard_leaves_a_branch_outside_the_unit_prefix_alone() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let path = dir.join("p1-W1-T9");
    let odd = bounded(worktree::add(&handle, &path, "feature/odd", &integ)).await.unwrap();
    bounded(worktree::discard(&handle, &odd)).await.unwrap();
    assert!(!path.exists());
    assert!(exists(&env.root, "feature/odd"), "only a `u/` unit branch is ever deleted");
    assert!(exists(&env.root, &integ));
}

#[tokio::test]
async fn add_refuses_a_folder_that_exists_and_names_prune() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let _first = unit(&handle, &dir, "T1", &integ).await;
    match bounded(worktree::add(&handle, &dir.join("p1-W1-T1"), "u/W1/T1b", &integ)).await {
        Err(GitError::Failed(why)) => assert!(why.contains("teff worktrees prune"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(!exists(&env.root, "u/W1/T1b"));
}

#[test]
fn unit_names_follow_the_templates_and_bad_ones_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (library, root) = (tmp.path().join("lib dir"), tmp.path().join("proj"));
    let vars = UnitVars { plan: "p1", wave: "W1", unit: "T1", library: &library, root: &root };

    assert_eq!(worktree::unit_branch("u/${wave.id}/${unit.id}", &vars).unwrap(), "u/W1/T1");
    assert!(matches!(worktree::unit_branch("u/${unit.id} x", &vars), Err(GitError::Refused(_))));
    assert!(matches!(worktree::unit_branch("u/${nope}", &vars), Err(GitError::Refused(_))));

    let base = worktree::base_dir("${library}/worktrees", &vars).unwrap();
    assert_eq!(base, PathBuf::from(format!("{}/worktrees", library.display())));
    assert_eq!(worktree::base_dir("wt", &vars).unwrap(), root.join("wt"), "a relative folder lies under the project root");
    assert_eq!(worktree::unit_dir(&base, &vars), base.join("p1-W1-T1"));
    let odd = UnitVars { unit: "T 1/x", ..vars };
    assert_eq!(worktree::unit_dir(&base, &odd), base.join("p1-W1-T-1-x"));

    assert_eq!(worktree::merge_subject("u/W1/T1"), "chore: merge u/W1/T1");
    let long = worktree::merge_subject(&format!("u/{}", "x".repeat(300)));
    assert!(long.chars().count() <= 100 && teff_core::git::runner::merge_message(&long));
}

fn report(ok: bool) -> TaskReport {
    TaskReport { ok, summary: if ok { "ran".into() } else { "broke".into() }, changed: Vec::new(), review: None, gate: None, deferred: Vec::new() }
}

#[derive(Default)]
struct Log(Mutex<Vec<String>>);

impl Log {
    fn add(&self, line: impl Into<String>) {
        self.0.lock().unwrap().push(line.into());
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// The wanted lines appear in this order; other lines may lie between them.
fn in_order(log: &[String], wanted: &[&str]) {
    let mut at = 0;
    for want in wanted {
        match log[at..].iter().position(|l| l == want) {
            Some(i) => at += i + 1,
            None => panic!("`{want}` is not in the log after line {at}:\n{log:#?}"),
        }
    }
}

/// The session's side with real worktrees: each task writes and commits in its own tree; `clash` makes both rewrite `initial.rs`.
struct Exec {
    git: Git,
    dir: PathBuf,
    clash: bool,
    log: Arc<Log>,
    units: Mutex<HashMap<String, UnitWorktree>>,
}

impl WaveExec for Exec {
    fn run_task<'a>(&'a self, task: &'a TaskPlan, _fix: Option<Vec<String>>) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            self.log.add(format!("run {}", task.id));
            let Some(path) = self.units.lock().unwrap().get(&task.id).map(|u| u.path.clone()) else { return report(false) };
            std::fs::write(path.join(&task.write_set[0]), format!("{}\n", task.id)).unwrap();
            if self.clash {
                std::fs::write(path.join("initial.rs"), format!("{} wins\n", task.id)).unwrap();
            }
            git(&path, &["add", "-A"]);
            git(&path, &["commit", "-m", &format!("feat: task {}", task.id)]);
            report(true)
        })
    }

    fn unit_start<'a>(&'a self, wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.log.add(format!("unit_start {}", task.id));
            let branch = format!("u/{}/{}", wave.id, task.id);
            let wt = worktree::add(&self.git, &self.dir.join(&task.id), &branch, &refs.integ).await.map_err(|e| e.to_string())?;
            self.units.lock().unwrap().insert(task.id.clone(), wt);
            Ok(())
        })
    }

    fn unit_end<'a>(&'a self, _wave: &'a Wave, refs: &'a WaveRefs, task: &'a TaskPlan, passed: bool) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.log.add(format!("unit_end {} {passed}", task.id));
            let Some(wt) = self.units.lock().unwrap().remove(&task.id) else { return Ok(()) };
            if !passed {
                return Ok(());
            }
            match worktree::merge(&self.git, &wt, &refs.integ).await.map_err(|e| e.to_string())? {
                MergeOutcome::Merged => worktree::remove(&self.git, &wt).await.map_err(|e| e.to_string()),
                MergeOutcome::Conflict(paths) => Err(format!("merge conflict in {}", paths.join(", "))),
            }
        })
    }

    fn gate_commands<'a>(&'a self, _wave: &'a Wave, _changed: &'a [String]) -> BoxFuture<'a, GateCommands> {
        Box::pin(async { GateCommands::default() })
    }

    fn check<'a>(&'a self, _command: &'a str) -> BoxFuture<'a, CheckResult> {
        Box::pin(async { CheckResult { ok: true, detail: String::new() } })
    }

    fn changed<'a>(&'a self, _base: &'a str) -> BoxFuture<'a, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn review<'a>(&'a self, _req: &'a WaveReview<'a>) -> BoxFuture<'a, Result<Option<Vec<teff_core::workflow::Issue>>, String>> {
        Box::pin(async { Ok(None) })
    }

    fn note<'a>(&'a self, text: String) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.log.add(format!("note {text}")) })
    }

    fn error<'a>(&'a self, text: String) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.log.add(format!("error {text}")) })
    }

    fn status<'a>(&'a self, _text: String) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn cancelled(&self) -> bool {
        false
    }
}

fn two_tasks() -> Plan {
    let task = |id: &str, file: &str| TaskPlan { id: id.into(), title: format!("task {id}"), write_set: vec![file.into()], ..Default::default() };
    Plan { understanding: "two tasks".into(), tasks: vec![task("T1", "a.rs"), task("T2", "b.rs")], ..Default::default() }
}

async fn run_plan(env: &Env, handle: &Git, clash: bool) -> (teff_core::workflow::waves::run::RunSummary, Arc<Log>, PathBuf) {
    let log = Arc::new(Log::default());
    let dir = dir_of(env);
    let exec = Exec { git: handle.clone(), dir: dir.clone(), clash, log: log.clone(), units: Mutex::new(HashMap::new()) };
    let cfg = GitCfg::default();
    let waves_git = WaveGit { git: handle, cfg: &cfg, plan_id: "p1", repo: None };
    let plan = two_tasks();
    let waves = plan_waves(&plan, &WavesCfg { enabled: true, min_units: 1, ..Default::default() }).unwrap();
    let opts = WaveOpts { max_parallel: 2, review_per_wave: false, ship: Some(ShipMode::MergeNoFf), ci: None, ci_before_ship: false };
    let run_env = WaveEnv { plan: &plan, exec: &exec, git: Some(&waves_git as &dyn WaveGitOps), ci: None, hooks: Vec::new(), board: None, opts };
    let summary = bounded(run_waves(&waves, &run_env)).await;
    (summary, log, dir)
}

#[tokio::test]
async fn the_wave_run_starts_a_worktree_per_task_and_merges_each_before_the_gate() {
    let Some((env, handle)) = repo() else { return };
    let (summary, log, dir) = run_plan(&env, &handle, false).await;
    assert_eq!(summary.stopped, None, "{:?}", log.all());
    assert_eq!(summary.shipped, ["W1"]);
    in_order(&log.all(), &["unit_start T1", "unit_start T2", "run T1", "run T2", "unit_end T1 true", "unit_end T2 true"]);

    assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");
    assert!(env.root.join("a.rs").exists() && env.root.join("b.rs").exists());
    assert_eq!(git(&env.root, &["rev-list", "--merges", "--count", "main"]), "3", "two unit merges and the wave merge");
    assert!(bounded(worktree::list(&handle, &dir)).await.unwrap().is_empty(), "passed tasks leave no worktree");
}

#[tokio::test]
async fn a_conflicting_task_fails_the_wave_with_its_paths_and_keeps_its_worktree() {
    let Some((env, handle)) = repo() else { return };
    let (summary, log, dir) = run_plan(&env, &handle, true).await;
    let Some((wave, why)) = summary.stopped else { panic!("{:?}", log.all()) };
    assert_eq!(wave, "W1");
    assert!(why.contains("task T2") && why.contains("merge conflict in initial.rs"), "{why}");
    assert!(summary.shipped.is_empty());

    assert_eq!(git(&env.root, &["branch", "--show-current"]), "integ/p1-W1", "the failed merge leaves the integration branch checked out");
    assert_eq!(git(&env.root, &["status", "--porcelain"]), "");
    assert!(env.root.join("a.rs").exists() && !env.root.join("b.rs").exists(), "T1 merged, T2 did not");
    let left = bounded(worktree::list(&handle, &dir)).await.unwrap();
    assert_eq!(left.iter().map(|w| w.branch.as_str()).collect::<Vec<_>>(), ["u/W1/T2"]);
}

#[tokio::test]
async fn a_tool_write_outside_the_unit_worktree_is_refused() {
    let env = tools_common::Env::new();
    // The folder lies in teff's home, as the default `${library}` one does; writes there are for the unit alone.
    let wt = env.home.join("worktrees").join("p1-W1-T1");
    std::fs::create_dir_all(wt.join("src")).unwrap();
    let write = tools_common::tool(&tools_common::session_tools(&env), "write");
    let cx = env.with_write_set("c1", &["src/"]);
    let bound = tool::bind_unit_root(&cx.session, &["src/".to_string()], wt.clone());
    assert_eq!(cx.unit_root(), Some(wt.clone()));
    assert_eq!(cx.rel(&wt.join("src").join("a.rs")).as_deref(), Some("src/a.rs"));

    let inside = tools_common::run(&write, json!({"path": "src/a.rs", "content": "a\n"}), &cx).await;
    assert_eq!(inside.status, ToolStatus::Ok, "{}", inside.content);
    assert!(wt.join("src").join("a.rs").exists(), "a relative path lands in the worktree");
    assert!(!env.root.join("src").join("a.rs").exists(), "and not in the project tree");

    let main = env.root.join("src").join("b.rs");
    for path in [main.to_string_lossy().into_owned(), "../../../proj/src/c.rs".into(), "../../d.rs".into()] {
        let out = tools_common::run(&write, json!({"path": path, "content": "x\n"}), &cx).await;
        assert_eq!(out.status, ToolStatus::Failed, "{path}: {}", out.content);
        assert!(out.content.contains("outside the unit worktree") || out.content.contains("off limits"), "{path}: {}", out.content);
    }
    assert!(!main.exists() && !env.root.join("src").join("c.rs").exists() && !env.home.join("d.rs").exists());
    assert_eq!(cx.clone().rooted().root, wt);

    // Another write set, a reader and another session are not moved.
    assert_eq!(env.with_write_set("c2", &["src/deep/"]).unit_root(), Some(wt.clone()));
    assert_eq!(env.with_write_set("c3", &["docs/"]).unit_root(), None);
    assert_eq!(env.cx("c4").unit_root(), None);
    let mut other = env.with_write_set("c5", &["src/"]);
    other.session = SessionId("another".into());
    assert_eq!(other.unit_root(), None);

    // Ending the unit puts the agent back on the project root.
    drop(bound);
    assert_eq!(cx.unit_root(), None);
    let back = tools_common::run(&write, json!({"path": "src/e.rs", "content": "e\n"}), &cx).await;
    assert_eq!(back.status, ToolStatus::Ok, "{}", back.content);
    assert!(env.root.join("src").join("e.rs").exists());
}


/// A read tool that records the roots a call sees (shell, search and the code tools start from `cx.root`).
struct Where {
    def: teff_core::tool::ToolDef,
    seen: Arc<Mutex<Vec<(PathBuf, PathBuf, PathBuf)>>>,
}

impl teff_core::tool::Tool for Where {
    fn def(&self) -> &teff_core::tool::ToolDef {
        &self.def
    }
    fn target(&self, input: &serde_json::Value) -> String {
        input.to_string()
    }
    fn actions(&self, _input: &serde_json::Value, _cx: &teff_core::tool::ToolCx) -> Result<Vec<teff_core::tool::Action>, teff_core::tool::ActionError> {
        Ok(vec![teff_core::tool::Action::new(teff_core::tool::ActionKind::Read, "where")])
    }
    fn call<'a>(&'a self, _input: serde_json::Value, cx: &'a teff_core::tool::ToolCx) -> BoxFuture<'a, teff_core::tool::ToolOutput> {
        Box::pin(async move {
            self.seen.lock().unwrap().push((cx.root.clone(), cx.work_root(), cx.resolve("x.txt")));
            teff_core::tool::ToolOutput::ok("seen")
        })
    }
}

/// Runs one unit the way the wave flow does: binds the worktree under the turn's session, then spawns the writer through the manager (a fresh session).
struct InUnit {
    wt: PathBuf,
    ok: Arc<Mutex<Option<(bool, String)>>>,
}

impl teff_core::engine::Pipeline for InUnit {
    fn turn<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), teff_core::engine::EngineError>> {
        Box::pin(async move {
            let set = vec!["src/".to_string()];
            let _bound = tool::bind_unit_root(t.session(), &set, self.wt.clone());
            let manager = t.get::<teff_core::subagents::Manager>().expect("the manager is wired");
            let request = teff_core::subagents::SpawnRequest {
                role: teff_core::subagents::SubRole::Implementor,
                task: Some("T1".into()),
                goal: "write src".into(),
                context: Vec::new(),
                write_set: set,
                checks: Vec::new(),
                commands: Vec::new(),
                agent: None,
            };
            let result = manager.run(t, request).await;
            *self.ok.lock().unwrap() = Some((result.ok, result.summary));
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_unit_agents_tools_run_in_its_worktree() {
    use teff_core::session::{Approvals, SessionOptions, prepare_in};
    use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};

    let env = loop_common::Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[local]\n[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['read(*)','where(*)']\n").unwrap();
    let wt = env.tmp.path().join("unit-wt");
    std::fs::create_dir_all(wt.join("src")).unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let ret = json!({"files_changed": [], "check_output": "ok", "summary": "done"}).to_string();
    let script = ScriptedProvider::new(vec![tool_reply("", &[("w", "where", json!({}))]), text_reply(&ret)]);
    let tools: Vec<Arc<dyn tool::Tool>> = vec![Arc::new(Where {
        def: tool::ToolDef { name: "where".into(), description: "where".into(), schema: json!({"type": "object"}), read_only: true },
        seen: seen.clone(),
    })];
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let ran = Arc::new(Mutex::new(None));
    let pipeline = InUnit { wt: wt.clone(), ok: ran.clone() };
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut teff_core::engine::EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(loop_common::Tools(tools)));
            b.pipeline(Arc::new(pipeline));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    bounded(loop_common::started(&mut front)).await;
    bounded(loop_common::run_turn(&mut front, "go")).await;
    bounded(loop_common::finish(front, handle)).await;

    let seen = seen.lock().unwrap().clone();
    assert!(ran.lock().unwrap().is_some(), "the writer subagent ran");
    assert_eq!(seen.len(), 1, "the tool ran once: {seen:?}");
    let (root, work, resolved) = &seen[0];
    assert_eq!(root, &wt, "the tool context root is the unit worktree, not the project root");
    assert_eq!(work, &wt);
    assert_eq!(resolved, &wt.join("x.txt"));
    assert_ne!(root, &env.root);
}


/// Reviews one task while its unit worktree is bound under the turn's session, as the wave flow binds it.
struct ReviewInUnit {
    wt: PathBuf,
    task: TaskPlan,
}

impl teff_core::engine::Pipeline for ReviewInUnit {
    fn turn<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), teff_core::engine::EngineError>> {
        Box::pin(async move {
            let gate = t.get::<teff_core::gate::GateBridge>().expect("the gate is wired");
            let _bound = tool::bind_unit_root(t.session(), &self.task.write_set, self.wt.clone());
            gate.review(t, &self.task, teff_gate::Attempt::default()).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_gate_review_runs_every_check_in_the_unit_worktree() {
    use teff_core::session::{Approvals, SessionOptions, prepare_in};
    use teff_core::testing::{ScriptedProvider, StaticModels};

    let env = loop_common::Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[local]
judge='off'
[plan]
enforce=false
[permissions]
mode='auto'
ask=[]
").unwrap();
    // Each check leaves a marker in the folder it ran in.
    let checks = json!({"checks": {"typecheck": "echo t > ran-typecheck.txt", "lint": "echo l > ran-lint.txt"}, "output": {"narration": "keep"}});
    std::fs::write(env.home().join("workflow.json"), checks.to_string()).unwrap();
    let wt = env.tmp.path().join("unit-wt");
    std::fs::create_dir_all(&wt).unwrap();
    let task = TaskPlan {
        id: "T1".into(),
        title: "component".into(),
        steps: vec!["update a component".into()],
        write_set: vec!["a.txt".into()],
        verification: vec!["echo v > ran-verify.txt".into()],
        requirements: vec!["a component".into()],
        files: vec!["a.txt".into()],
        est_lines: 20,
        ..Default::default()
    };

    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let pipeline = ReviewInUnit { wt: wt.clone(), task };
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b: &mut teff_core::engine::EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
            b.pipeline(Arc::new(pipeline));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    bounded(loop_common::started(&mut front)).await;
    bounded(loop_common::run_turn(&mut front, "go")).await;
    bounded(loop_common::finish(front, handle)).await;

    for marker in ["ran-typecheck.txt", "ran-verify.txt", "ran-lint.txt"] {
        assert!(wt.join(marker).exists(), "{marker} must be written in the unit worktree");
        assert!(!env.root.join(marker).exists(), "{marker} must not be written in the project root");
    }
}


// ---- fix-w22-wt: findings 5, 6 and 7 of the W22 review ----

/// A repository in a `loop_common` project: `main` with one commit, local identity, no signing.
fn session_repo(env: &loop_common::Env) -> bool {
    let run = |args: &[&str]| Command::new("git").arg("-C").arg(&env.root).args(args).output();
    match run(&["init", "-b", "main"]) {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            eprintln!("default taken: git tests not run in sandbox: {}", String::from_utf8_lossy(&o.stderr));
            return false;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(e) => panic!("git init: {e}"),
    }
    for (key, value) in [("user.name", "Test"), ("user.email", "test@example.invalid"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
        git(&env.root, &["config", key, value]);
    }
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git(&env.root, &["add", "initial.rs"]);
    // dated in the past: memory check counts a commit in the same second as the first recorded one as teff's
    let dated = Command::new("git").arg("-C").arg(&env.root).args(["commit", "-m", "chore: initial"])
        .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z").env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z").output().unwrap();
    assert!(dated.status.success(), "{}", String::from_utf8_lossy(&dated.stderr));
    true
}

/// Writes each task's first write-set file in the unit worktree its agent is bound to.
struct UnitWriter;

impl teff_core::workflow::TaskRunner for UnitWriter {
    fn run<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, _plan: &'a Plan, task: &'a teff_core::workflow::RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            let set = &task.task.write_set;
            let root = tool::unit_root_for(t.session(), set).expect("the unit worktree is bound");
            std::fs::write(root.join(&set[0]), format!("{}\n", task.task.id)).unwrap();
            TaskReport { ok: true, summary: "ran".into(), changed: set.clone(), review: None, gate: None, deferred: Vec::new() }
        })
    }
}

/// What a wave pipeline found: how each plan's run ended, and the check report after the last one.
#[derive(Default)]
struct Found {
    stopped: Vec<Option<(String, String)>>,
    unrecorded: Vec<String>,
}

/// Runs each plan through the real wave executor (`TurnExec`) in worktree mode, one plan per turn.
struct Waves {
    plans: Mutex<Vec<Plan>>,
    found: Arc<Mutex<Found>>,
}

impl teff_core::engine::Pipeline for Waves {
    fn turn<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), teff_core::engine::EngineError>> {
        Box::pin(async move {
            use teff_gate::{Behaviour, GateResult, GateVerdict, Phase};
            let plan = self.plans.lock().unwrap().remove(0);
            let gate = t.get::<teff_core::gate::GateBridge>().expect("the gate is wired");
            let result = GateResult { phase: Phase::Plan, verdict: GateVerdict::Yes, weight: 1.0, behaviour: Behaviour::Proceed, hard: Vec::new(), soft: Vec::new(), missing: Vec::new(), conflicts: Vec::new(), evidence_refs: Vec::new(), notes: Vec::new() };
            let (settings, root) = (t.settings().clone(), t.shared().root.clone());
            let waves = plan_waves(&plan, &WavesCfg { enabled: true, min_units: 1, ..Default::default() }).unwrap();
            let project = teff_store::ProjectRef { id: String::new(), name: String::new(), root: root.clone(), is_git: true };
            let handle = Git::open(&root, &project).expect("a git project");
            let exec = teff_core::workflow::waves::turn::TurnExec::new(t, Arc::new(UnitWriter), gate, None, &plan, &result);
            let plan_id = exec.plan_id().to_string();
            let summary = {
                let waves_git = WaveGit { git: &handle, cfg: &settings.workflow.git, plan_id: &plan_id, repo: None };
                let opts = WaveOpts { max_parallel: 2, review_per_wave: false, ship: Some(ShipMode::Off), ci: None, ci_before_ship: false };
                let env = WaveEnv { plan: &plan, exec: &exec, git: Some(&waves_git as &dyn WaveGitOps), ci: None, hooks: Vec::new(), board: None, opts };
                run_waves(&waves, &env).await
            };
            let (t, _reports) = exec.finish();
            let _ = t.db().flush();
            let report = teff_core::memory::check::run_checks(t.db(), &root).unwrap();
            let mut found = self.found.lock().unwrap();
            found.stopped.push(summary.stopped);
            found.unrecorded = report.lines.iter().find(|l| l.name == "commits_without_row").map(|l| l.ids.clone()).unwrap_or_default();
            Ok(())
        })
    }
}

fn unit_plan(understanding: &str, ids: [&str; 2]) -> Plan {
    let task = |id: &str, file: &str| TaskPlan { id: id.into(), title: format!("task {id}"), write_set: vec![file.into()], ..Default::default() };
    Plan { understanding: understanding.into(), tasks: vec![task(ids[0], "a.rs"), task(ids[1], "b.rs")], ..Default::default() }
}

/// Opens a worktree-mode session in a fresh repository and runs `plans` through it, one per turn.
async fn run_waves_in_session(plans: Vec<Plan>) -> Option<(loop_common::Env, Found)> {
    use teff_core::session::Approvals;
    let env = loop_common::Env::new();
    if !session_repo(&env) {
        return None;
    }
    let turns = plans.len();
    let workflow = json!({"git": {"enabled": true, "mode": "waves", "isolation": "worktree", "commit": "per_task", "push": "never", "dirty_tree": "continue"}});
    kit::configure(&env.home(), false, "", Some(workflow));
    let found = Arc::new(Mutex::new(Found::default()));
    let pipeline = Waves { plans: Mutex::new(plans), found: found.clone() };
    let provider = teff_core::testing::ScriptedProvider::new(vec![kit::done("feat: add search"); 8]);
    let opened = kit::open(&env.home(), &env.root, provider, kit::standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        b.pipeline(Arc::new(pipeline));
    });
    let (mut front, handle) = (opened.front, opened.handle);
    bounded(loop_common::started(&mut front)).await;
    for _ in 0..turns {
        bounded(loop_common::run_turn(&mut front, "execute")).await;
    }
    bounded(loop_common::finish(front, handle)).await;
    let found = std::mem::take(&mut *found.lock().unwrap());
    Some((env, found))
}

#[tokio::test]
async fn a_failed_batch_start_discards_the_empty_worktrees_it_made_and_the_wave_can_run_again() {
    // `T 2` is not a valid branch name part, so its worktree add is refused after T1's was made.
    let plans = vec![unit_plan("first try", ["T1", "T 2"]), unit_plan("second try", ["T1", "T2"])];
    let Some((env, found)) = run_waves_in_session(plans).await else { return };

    let Some((_, why)) = found.stopped[0].clone() else { panic!("the first run must stop: {:?}", found.stopped) };
    assert!(why.contains("worktree"), "{why}");
    assert!(!exists(&env.root, "u/W1/T1"), "T1 held no work: its unit branch is discarded");
    let listed = git(&env.root, &["worktree", "list", "--porcelain"]);
    assert_eq!(listed.matches("worktree ").count(), 1, "only the main tree is left:\n{listed}");
    assert_eq!(found.stopped[1], None, "the wave starts again: {:?}", found.stopped);
    assert!(env.root.join("a.rs").exists() && env.root.join("b.rs").exists(), "and merges its units");
}

#[tokio::test]
async fn a_unit_merge_commit_is_recorded_so_memory_check_does_not_miss_it() {
    let Some((env, found)) = run_waves_in_session(vec![unit_plan("record merges", ["T1", "T2"])]).await else { return };
    assert_eq!(found.stopped, [None]);
    let merges = git(&env.root, &["log", "--merges", "--format=%H"]);
    assert_eq!(merges.lines().count(), 2, "two unit merge commits: {merges}");
    assert!(found.unrecorded.is_empty(), "commits_without_row: {:?}", found.unrecorded);
}

#[tokio::test]
async fn a_worktree_with_work_is_kept_when_discarding_empty_ones() {
    let Some((env, handle)) = repo() else { return };
    let integ = integ(&env);
    let dir = dir_of(&env);
    let empty = unit(&handle, &dir, "T1", &integ).await;
    let committed = unit(&handle, &dir, "T2", &integ).await;
    let dirty = unit(&handle, &dir, "T3", &integ).await;
    commit_in(&committed, "b.rs", "b\n");
    std::fs::write(dirty.path.join("half.rs"), "half\n").unwrap();

    assert!(bounded(worktree::discard_if_empty(&handle, &empty, &integ)).await.unwrap());
    assert!(!bounded(worktree::discard_if_empty(&handle, &committed, &integ)).await.unwrap());
    assert!(!bounded(worktree::discard_if_empty(&handle, &dirty, &integ)).await.unwrap());
    assert!(!empty.path.exists() && !exists(&env.root, "u/W1/T1"));
    assert!(committed.path.exists() && exists(&env.root, "u/W1/T2"));
    assert!(dirty.path.exists() && exists(&env.root, "u/W1/T3"));
}

#[test]
fn a_read_only_unit_root_moves_reads_and_never_writes() {
    let env = tools_common::Env::new();
    let wt = env.home.join("worktrees").join("p1-W1-T1");
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::write(wt.join("src").join("a.rs"), "changed\n").unwrap();
    let cx = env.cx("r1");
    let bound = tool::bind_read_root(&cx.session, wt.clone());

    assert_eq!(cx.unit_root(), None, "a read root is not a write root");
    assert_eq!(cx.read_root(), Some(wt.clone()));
    assert_eq!(cx.work_root(), wt);
    assert_eq!(cx.resolve("src/a.rs"), wt.join("src").join("a.rs"));
    assert_eq!(cx.rel(&wt.join("src").join("a.rs")).as_deref(), Some("src/a.rs"), "a worktree path lies inside the root");
    assert_eq!(cx.clone().rooted().root, wt);
    let mut other = env.cx("r2");
    other.session = SessionId("another".into());
    assert_eq!(other.read_root(), None, "another session is not moved");
    assert_eq!(tool::unit_root_for(&cx.session, &["src/".to_string()]), None);

    drop(bound);
    assert_eq!(cx.read_root(), None);
    assert_eq!(cx.work_root(), env.root);
}


/// Runs one writing task through the subagent runner while its unit worktree is bound, as the wave flow binds it.
struct RunInUnit {
    wt: PathBuf,
    done: Arc<Mutex<Option<TaskReport>>>,
}

impl teff_core::engine::Pipeline for RunInUnit {
    fn turn<'a>(&'a self, t: &'a mut teff_core::engine::Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), teff_core::engine::EngineError>> {
        Box::pin(async move {
            let task = TaskPlan { id: "T1".into(), title: "change src".into(), steps: vec!["edit".into()], write_set: vec!["src/".into()], requirements: vec!["it works".into()], ..Default::default() };
            let plan = Plan { understanding: "change src".into(), tasks: vec![task.clone()], ..Default::default() };
            let routed = teff_core::workflow::RoutedTask { task, role: teff_core::protocol::Role::Worker, difficulty: 0.1, confidence: 1.0, attempt: 1, fix: None };
            let _bound = tool::bind_unit_root(t.session(), &routed.task.write_set, self.wt.clone());
            let manager = t.get::<teff_core::subagents::Manager>().expect("the manager is wired");
            let runner = teff_core::subagents::SubagentRunner::new(manager);
            let report = teff_core::workflow::TaskRunner::run(&runner, t, &plan, &routed).await;
            *self.done.lock().unwrap() = Some(report);
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_reviewer_of_a_unit_task_reads_the_unit_worktree() {
    use teff_core::session::{Approvals, SessionOptions, prepare_in};
    use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};

    let env = loop_common::Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[local]\n[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['read(*)','where(*)']\n").unwrap();
    let wt = env.tmp.path().join("unit-wt");
    std::fs::create_dir_all(wt.join("src")).unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let writer = json!({"files_changed": [], "check_output": "ok", "summary": "done"}).to_string();
    let reviewer = json!({"approved": true, "issues": []}).to_string();
    let script = ScriptedProvider::new(vec![tool_reply("", &[("w", "where", json!({}))]), text_reply(&writer), tool_reply("", &[("r", "where", json!({}))]), text_reply(&reviewer)]);
    let tools: Vec<Arc<dyn tool::Tool>> = vec![Arc::new(Where {
        def: tool::ToolDef { name: "where".into(), description: "where".into(), schema: json!({"type": "object"}), read_only: true },
        seen: seen.clone(),
    })];
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let done = Arc::new(Mutex::new(None));
    let pipeline = RunInUnit { wt: wt.clone(), done: done.clone() };
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut teff_core::engine::EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(loop_common::Tools(tools)));
            b.pipeline(Arc::new(pipeline));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    bounded(loop_common::started(&mut front)).await;
    bounded(loop_common::run_turn(&mut front, "go")).await;
    bounded(loop_common::finish(front, handle)).await;

    assert!(done.lock().unwrap().is_some(), "the task ran");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "the writer and the reviewer each ran the tool once: {seen:?}");
    assert_eq!(seen[0].0, wt, "the writer works in the worktree");
    let (root, work, resolved) = &seen[1];
    assert_eq!(root, &wt, "the reviewer's tool context root is the unit worktree it reviews");
    assert_eq!(work, &wt);
    assert_eq!(resolved, &wt.join("x.txt"));
    assert_ne!(root, &env.root);
}
