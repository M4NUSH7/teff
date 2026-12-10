//! Local branch prune: selection order, keeps, deletion with `branch -d` only, and the `plan_done` trigger.

use crate::workflow_kit as kit;
use crate::loop_common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::config;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::git::neverprune::{self, Mark};
use teff_core::git::prune::{self, Keep};
use teff_core::git::runner::allowed_admin;
use teff_core::git::{Git, GitError};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_core::workflow::{GitFlow, RoutedTask, TaskReport};
use teff_gate::plan::{Plan, TaskPlan};

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A temp repo on `main` with one commit; `None` when git cannot run here.
fn repo() -> Option<Env> {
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
    git(&env.root, &["config", "user.name", "Test"]);
    git(&env.root, &["config", "user.email", "test@example.invalid"]);
    commit(&env.root, "initial.rs");
    Some(env)
}

fn commit(root: &Path, file: &str) {
    std::fs::write(root.join(file), format!("{file}\n")).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-m", &format!("chore: {file}")]);
}

/// A branch off the current one with one commit of its own; the current branch is kept.
fn branch(root: &Path, name: &str) {
    let back = git(root, &["branch", "--show-current"]);
    git(root, &["switch", "-c", name]);
    commit(root, &format!("{}.rs", name.replace('/', "-")));
    git(root, &["switch", &back]);
}

fn merge(root: &Path, name: &str) {
    git(root, &["merge", "--no-ff", "-m", &format!("merge {name}"), name]);
}

fn exists(root: &Path, name: &str) -> bool {
    raw(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{name}")]).status.success()
}

fn open(env: &Env) -> Git {
    let project = teff_store::project::discover(&env.root).unwrap();
    Git::open(&env.root, &project).expect("a git project")
}

fn kept(plan: &prune::Plan, name: &str) -> Option<Keep> {
    plan.keep.iter().find(|(n, _)| n == name).map(|(_, k)| k.clone())
}

fn cfg() -> config::Git {
    config::Git::default()
}

fn mark_value(root: &Path, branch: &str) -> Option<String> {
    let out = raw(root, &["config", "--local", "--get", &format!("branch.{branch}.teffNeverprune")]);
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[tokio::test]
async fn merged_unit_branch_is_deleted_under_after_main_merge() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/done");
    branch(root, "feat/open");
    merge(root, "feat/done");
    let mut config = cfg();
    config.prune.unit = "after_main_merge".into();
    let g = open(&env);
    let plan = prune::plan(&g, &config, now()).await.unwrap();
    assert_eq!(plan.delete, ["feat/done"]);
    assert_eq!(kept(&plan, "feat/open"), Some(Keep::NotMerged));
    let ran = prune::run(&g, &config, now(), false).await.unwrap();
    assert_eq!(ran.delete, ["feat/done"]);
    assert!(!exists(root, "feat/done"));
    assert!(exists(root, "feat/open"));
}

#[tokio::test]
async fn after_wave_merge_deletes_a_unit_branch_merged_into_integ_before_main() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/a");
    git(root, &["switch", "-c", "integ/w1"]);
    merge(root, "feat/a");
    let g = open(&env);
    let plan = prune::plan(&g, &cfg(), now()).await.unwrap();
    assert_eq!(plan.delete, ["feat/a"]);
    assert_eq!(kept(&plan, "integ/w1"), Some(Keep::Current));
    prune::run(&g, &cfg(), now(), false).await.unwrap();
    assert!(!exists(root, "feat/a"));
    assert!(exists(root, "integ/w1"));
}

#[tokio::test]
async fn after_main_merge_keeps_a_unit_branch_that_is_only_in_integ() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/a");
    git(root, &["switch", "-c", "integ/w1"]);
    merge(root, "feat/a");
    let mut config = cfg();
    config.prune.unit = "after_main_merge".into();
    let g = open(&env);
    let plan = prune::plan(&g, &config, now()).await.unwrap();
    assert!(plan.delete.is_empty(), "{plan:?}");
    assert_eq!(kept(&plan, "feat/a"), Some(Keep::NotMerged));
    prune::run(&g, &config, now(), false).await.unwrap();
    assert!(exists(root, "feat/a"));
}

#[tokio::test]
async fn never_policy_keeps_every_branch_of_that_kind() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    for name in ["feat/a", "fix/b", "wave/w", "integ/i"] {
        branch(root, name);
        merge(root, name);
    }
    let mut config = cfg();
    config.prune.unit = "never".into();
    let g = open(&env);
    let plan = prune::plan(&g, &config, now()).await.unwrap();
    assert_eq!(kept(&plan, "feat/a"), Some(Keep::Policy));
    assert_eq!(kept(&plan, "fix/b"), Some(Keep::Policy));
    assert_eq!(plan.delete, ["integ/i", "wave/w"]);
    prune::run(&g, &config, now(), false).await.unwrap();
    assert!(exists(root, "feat/a") && exists(root, "fix/b"));
    assert!(!exists(root, "wave/w") && !exists(root, "integ/i"));
}

#[tokio::test]
async fn marked_branch_is_kept_and_an_expired_mark_is_swept_then_the_branch_pruned() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    for name in ["feat/pinned", "feat/lapsed", "feat/timed"] {
        branch(root, name);
        merge(root, name);
    }
    let g = open(&env);
    let t = now();
    neverprune::set(&g, "feat/pinned", Mark::Forever, "main").await.unwrap();
    neverprune::set(&g, "feat/lapsed", Mark::Until(t - 100), "main").await.unwrap();
    neverprune::set(&g, "feat/timed", Mark::Until(t + 3600), "main").await.unwrap();
    let ran = prune::run(&g, &cfg(), t, false).await.unwrap();
    assert_eq!(ran.swept, ["feat/lapsed"]);
    assert_eq!(ran.delete, ["feat/lapsed"]);
    assert_eq!(kept(&ran, "feat/pinned"), Some(Keep::Marked(Mark::Forever)));
    assert_eq!(kept(&ran, "feat/timed"), Some(Keep::Marked(Mark::Until(t + 3600))));
    assert!(exists(root, "feat/pinned") && exists(root, "feat/timed"));
    assert!(!exists(root, "feat/lapsed"));
    assert_eq!(mark_value(root, "feat/lapsed"), None);
    assert_eq!(mark_value(root, "feat/pinned").as_deref(), Some("true"));
}

#[tokio::test]
async fn current_branch_and_worktree_branches_are_kept() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    for name in ["feat/tree", "feat/gone", "feat/here"] {
        branch(root, name);
        merge(root, name);
    }
    let tree = env.tmp.path().join("tree");
    git(root, &["worktree", "add", &tree.to_string_lossy(), "feat/tree"]);
    git(root, &["switch", "feat/here"]);
    let g = open(&env);
    let plan = prune::plan(&g, &cfg(), now()).await.unwrap();
    assert_eq!(kept(&plan, "feat/here"), Some(Keep::Current));
    assert!(matches!(kept(&plan, "feat/tree"), Some(Keep::Worktree(_))), "{plan:?}");
    assert_eq!(plan.delete, ["feat/gone"]);
    prune::run(&g, &cfg(), now(), false).await.unwrap();
    assert!(exists(root, "feat/here") && exists(root, "feat/tree"));
    assert!(!exists(root, "feat/gone"));
}

#[tokio::test]
async fn unmerged_branch_is_kept_and_no_force_delete_is_attempted() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/a");
    branch(root, "feat/other");
    merge(root, "feat/a");
    // HEAD on a branch without feat/a: git's own -d test refuses although main has it.
    git(root, &["switch", "feat/other"]);
    let mut config = cfg();
    config.prune.unit = "after_main_merge".into();
    let g = open(&env);
    let plan = prune::plan(&g, &config, now()).await.unwrap();
    assert_eq!(plan.delete, ["feat/a"]);
    let ran = prune::run(&g, &config, now(), false).await.unwrap();
    assert!(ran.delete.is_empty(), "{ran:?}");
    assert_eq!(kept(&ran, "feat/a"), Some(Keep::NotMerged));
    assert!(exists(root, "feat/a"));
    assert!(!allowed_admin(&["branch", "-D", "feat/a"]));
    assert!(!allowed_admin(&["branch", "--delete", "feat/a"]));
    match g.run_admin(&["branch", "-D", "feat/a"]).await {
        Err(GitError::Refused(_)) => {}
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(exists(root, "feat/a"));
}

#[tokio::test]
async fn empty_branch_at_the_base_tip_is_kept() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    git(root, &["branch", "feat/new"]);
    let g = open(&env);
    let plan = prune::plan(&g, &cfg(), now()).await.unwrap();
    assert_eq!(kept(&plan, "feat/new"), Some(Keep::Empty));
    prune::run(&g, &cfg(), now(), false).await.unwrap();
    assert!(exists(root, "feat/new"));
    commit(root, "later.rs");
    let plan = prune::plan(&g, &cfg(), now()).await.unwrap();
    assert_eq!(plan.delete, ["feat/new"]);
    prune::run(&g, &cfg(), now(), false).await.unwrap();
    assert!(!exists(root, "feat/new"));
}

#[tokio::test]
async fn default_and_protected_branches_are_never_deleted() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/keep");
    branch(root, "feat/drop");
    merge(root, "feat/keep");
    merge(root, "feat/drop");
    git(root, &["switch", "-c", "elsewhere"]);
    let mut config = cfg();
    config.protect = vec!["main".into(), "feat/keep".into()];
    let g = open(&env);
    let plan = prune::plan(&g, &config, now()).await.unwrap();
    assert_eq!(kept(&plan, "main"), Some(Keep::Default));
    assert_eq!(kept(&plan, "feat/keep"), Some(Keep::Protected));
    assert_eq!(plan.delete, ["feat/drop"]);
    prune::run(&g, &config, now(), false).await.unwrap();
    assert!(exists(root, "main") && exists(root, "feat/keep"));
    assert!(!exists(root, "feat/drop"));
}

#[tokio::test]
async fn remote_branches_survive() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    let remote = env.tmp.path().join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "--bare", "-b", "main"]);
    git(root, &["remote", "add", "origin", &remote.to_string_lossy()]);
    branch(root, "feat/shipped");
    merge(root, "feat/shipped");
    git(root, &["push", "origin", "main", "feat/shipped"]);
    let before = (git(root, &["ls-remote", "origin"]), git(root, &["branch", "-r"]));
    let g = open(&env);
    let ran = prune::run(&g, &cfg(), now(), false).await.unwrap();
    assert_eq!(ran.delete, ["feat/shipped"]);
    assert!(!exists(root, "feat/shipped"));
    assert!(ran.keep.iter().all(|(name, _)| !name.contains("origin")), "{ran:?}");
    let after = (git(root, &["ls-remote", "origin"]), git(root, &["branch", "-r"]));
    assert_eq!(before, after);
    assert!(before.0.contains("refs/heads/feat/shipped"));
}

#[tokio::test]
async fn dry_run_lists_without_deleting_or_sweeping() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    for name in ["feat/old", "feat/lapsed"] {
        branch(root, name);
        merge(root, name);
    }
    let g = open(&env);
    let t = now();
    neverprune::set(&g, "feat/lapsed", Mark::Until(t - 100), "main").await.unwrap();
    let dry = prune::run(&g, &cfg(), t, true).await.unwrap();
    assert_eq!(dry.delete, ["feat/lapsed", "feat/old"]);
    assert!(dry.swept.is_empty());
    assert!(exists(root, "feat/old") && exists(root, "feat/lapsed"));
    assert_eq!(mark_value(root, "feat/lapsed"), Some((t - 100).to_string()));
}

struct Scenario {
    plan: Plan,
}

impl Pipeline for Scenario {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            if let Err(reason) = policy.plan_start(t, &self.plan).await {
                t.io().emit(Event::Error { message: reason }).await;
                return Ok(());
            }
            let mut reports = Vec::new();
            for task in &self.plan.tasks {
                for path in &task.write_set {
                    let path = t.shared().root.join(path);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, "changed\n").unwrap();
                }
                let report = TaskReport {
                    ok: true,
                    summary: String::new(),
                    changed: task.write_set.clone(),
                    review: None,
                    gate: None,
                    deferred: Vec::new(),
                };
                let routed = RoutedTask {
                    task: task.clone(),
                    role: Role::Worker,
                    difficulty: 0.0,
                    confidence: 1.0,
                    attempt: 1,
                    fix: None,
                };
                policy.task_done(t, &self.plan, &routed, &report).await;
                reports.push(report);
            }
            policy.plan_done(t, &self.plan, &reports).await;
            Ok(())
        })
    }
}

/// One docs task, which commits on `main`, then `plan_done` runs the prune pass.
async fn turn(env: &Env, enabled: bool, deny: Option<&'static str>) -> Vec<Event> {
    let workflow: Value = json!({"git": {
        "enabled": enabled, "commit": "per_task", "push": "never", "dirty_tree": "continue",
        "prune": {"unit": "after_main_merge"}
    }});
    configure(&env.home(), false, "", Some(workflow));
    let provider = ScriptedProvider::new(vec![done("docs: update guide"); 2]);
    let o = open_session(env, provider, deny);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "execute").await;
    finish(front, handle).await;
    events
}

fn open_session(env: &Env, provider: ScriptedProvider, deny: Option<&'static str>) -> Opened {
    let scenario = Scenario {
        plan: Plan {
            decisions: Vec::new(),
            understanding: "Update Guide".into(),
            tasks: vec![TaskPlan {
                id: "T0".into(),
                title: "update guide".into(),
                write_set: vec!["docs/guide.md".into()],
                ..Default::default()
            }],
        },
    };
    kit::open(
        &env.home(),
        &env.root,
        provider,
        standard(2, 0.9),
        vec![],
        Approvals::DenyAll,
        move |b| {
            b.pipeline(Arc::new(scenario));
            if let Some(branch) = deny {
                b.hook(FnHook::new("prune-test", &[HookKind::PreGit], move |ev| {
                    let denied = matches!(
                        ev,
                        HookEvent::PreGit { action, args, .. }
                            if action == "prune" && args.last().map(String::as_str) == Some(branch)
                    );
                    if denied {
                        serde_json::from_value(json!({"decision": "deny", "reason": "pinned by hook"})).unwrap()
                    } else {
                        HookReply::default()
                    }
                }));
            }
        },
    )
}

fn pruned(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "prune" => Some(target.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn plan_done_prunes_emits_status_lines_and_honours_a_pre_git_deny() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    for name in ["feat/old-a", "feat/old-b", "feat/open"] {
        branch(root, name);
    }
    merge(root, "feat/old-a");
    merge(root, "feat/old-b");
    let events = turn(&env, true, Some("feat/old-b")).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(pruned(&events), ["feat/old-a"]);
    assert!(events.iter().any(|e| matches!(e, Event::Denied { action, .. } if action == "git prune")));
    assert!(!exists(root, "feat/old-a"));
    assert!(exists(root, "feat/old-b") && exists(root, "feat/open"));
    let again = turn(&env, true, None).await;
    assert_eq!(pruned(&again), ["feat/old-b"]);
    let quiet = turn(&env, true, None).await;
    assert!(pruned(&quiet).is_empty() && errors(&quiet).is_empty(), "{quiet:?}");
    assert!(exists(root, "feat/open"));
}

#[tokio::test]
async fn disabled_git_policy_prunes_nothing() {
    let Some(env) = repo() else { return };
    let root = &env.root;
    branch(root, "feat/old");
    merge(root, "feat/old");
    let events = turn(&env, false, None).await;
    assert!(pruned(&events).is_empty() && errors(&events).is_empty(), "{events:?}");
    assert!(exists(root, "feat/old"));
}
