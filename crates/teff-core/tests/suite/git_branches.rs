//! `/branches`, branch owners and the `git.protect_default` commit refusal.

use crate::commands_common;
use crate::workflow_kit as kit;
use crate::loop_common;
use crate::policy_common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::git::branches::{self, Row};
use teff_core::git::neverprune::{self, Mark};
use teff_core::git::Git;
use teff_core::permission::Verdict;
use teff_core::policy::Policy;
use teff_core::protocol::{Event, PermissionMode};
use teff_core::session::{Approvals, prepare_in};
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_core::workflow::GitFlow;
use teff_gate::plan::{Plan, TaskPlan};
use teff_store::TeffHome;

const T0: i64 = 1_700_000_000;
const NOW: i64 = 1_800_000_000;
const REASON: &str = "commit on the default branch main is refused (workflow.git.protect_default); next: create a branch with git switch -c <name>, commit there";

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// Commits `file` with the author and committer date `time`.
fn commit(root: &Path, file: &str, subject: &str, time: i64) {
    std::fs::write(root.join(file), format!("{subject}\n")).unwrap();
    git(root, &["add", file]);
    let date = format!("{time} +0000");
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["commit", "-m", subject])
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .output()
        .unwrap();
    assert!(out.status.success(), "commit {subject}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A repository on `main` with one commit; false when git cannot run here.
fn init(root: &Path) -> bool {
    let output = match Command::new("git").arg("-C").arg(root).args(["init", "-b", "main"]).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skip: git absent");
            return false;
        }
        Err(e) => panic!("git init: {e}"),
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if ["(NULL)", "1326", "denied", "Permission denied"].iter().any(|s| error.contains(s)) {
            eprintln!("default taken: git tests not run in sandbox: {error}");
            return false;
        }
        panic!("git init: {error}");
    }
    git(root, &["config", "user.name", "Test"]);
    git(root, &["config", "user.email", "test@example.invalid"]);
    commit(root, "initial.rs", "chore: initial", T0);
    true
}

fn repo() -> Option<commands_common::Env> {
    let env = commands_common::Env::new();
    init(&env.root).then_some(env)
}

fn open(env: &commands_common::Env) -> Git {
    Git::open(&env.root, &env.project()).expect("a git project")
}

/// The line whose first word is `branch`.
fn row_line<'a>(text: &'a str, branch: &str) -> &'a str {
    text.lines()
        .find(|l| l.split_whitespace().next() == Some(branch))
        .unwrap_or_else(|| panic!("no row for {branch} in\n{text}"))
}

fn plain_row(branch: &str) -> Row {
    Row {
        branch: branch.into(),
        current: false,
        worktree: None,
        owner: None,
        ahead: 0,
        behind: 0,
        merged: false,
        last_commit: (T0, "chore: initial".into()),
        mark: None,
    }
}

#[tokio::test]
async fn list_shows_main_and_two_feature_branches_with_counts() {
    let Some(env) = repo() else { return };
    git(&env.root, &["branch", "fix/b"]);
    for n in 1..=3 {
        commit(&env.root, &format!("m{n}.rs"), &format!("chore: main {n}"), T0 + n * 10);
    }
    git(&env.root, &["switch", "-c", "feat/a"]);
    for n in 1..=2 {
        commit(&env.root, &format!("a{n}.rs"), &format!("feat: a{n}"), T0 + 100 + n * 10);
    }
    git(&env.root, &["switch", "main"]);

    let rows = branches::list(&open(&env), "main", NOW).await.unwrap();
    assert_eq!(rows.iter().map(|r| r.branch.as_str()).collect::<Vec<_>>(), ["main", "feat/a", "fix/b"]);
    let main = &rows[0];
    assert!(main.current && main.worktree.is_some() && main.owner.is_none() && main.mark.is_none());
    assert_eq!((main.ahead, main.behind), (0, 0));
    assert_eq!(main.last_commit, (T0 + 30, "chore: main 3".to_string()));
    let feat = &rows[1];
    assert_eq!((feat.ahead, feat.behind, feat.merged, feat.current), (2, 0, false, false));
    assert_eq!(feat.last_commit, (T0 + 120, "feat: a2".to_string()));
    let fix = &rows[2];
    assert_eq!((fix.ahead, fix.behind, fix.merged), (0, 3, true));
    assert_eq!(fix.last_commit, (T0, "chore: initial".to_string()));
}

#[tokio::test]
async fn render_marks_the_current_branch_and_orders_default_first_then_newest() {
    let Some(env) = repo() else { return };
    git(&env.root, &["branch", "feat/old"]);
    git(&env.root, &["switch", "-c", "feat/new"]);
    let long = "feat: a subject that is much longer than the column";
    commit(&env.root, "new.rs", long, T0 + 500);
    git(&env.root, &["switch", "feat/old"]);
    commit(&env.root, "old.rs", "feat: old", T0 + 100);
    git(&env.root, &["switch", "feat/new"]);

    let mut rows = branches::list(&open(&env), "main", NOW).await.unwrap();
    branches::relocate(&mut rows, &env.root);
    let text = branches::render(&rows, "main", NOW);
    let lines: Vec<&str> = text.lines().collect();
    let header = format!("{:<16}{:<16}{:<10}{:<7}{:<8}{:<30}neverprune", "branch", "worktree", "owner", "+/-", "merged", "last commit");
    assert_eq!(lines[0], header);
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[1].starts_with("main "), "{text}");
    assert!(!lines[1].contains('*'), "{text}");
    assert!(lines[1].contains("2023-11-14 chore: initial"), "{text}");
    assert!(lines[2].starts_with(&format!("{:<16}", "feat/new *")), "{text}");
    assert!(lines[3].starts_with("feat/old "), "{text}");
    let merged: String = lines[1].chars().skip(16 + 16 + 10 + 7).take(8).collect();
    assert_eq!(merged.trim(), "-");
    let merged: String = lines[3].chars().skip(16 + 16 + 10 + 7).take(8).collect();
    assert_eq!(merged.trim(), "no");
    let counts: String = lines[2].chars().skip(16 + 16 + 10).take(7).collect();
    assert_eq!(counts.trim(), "1/0");

    let cell: String = lines[2].chars().skip(16 + 16 + 10 + 7 + 8).take(30).collect();
    assert_eq!(cell.trim_end().chars().count(), 28, "{cell:?}");
    assert!(cell.trim_end().ends_with("..."), "{cell:?}");
    assert!(cell.starts_with("2023-11-14 feat: a subjec..."), "{cell:?}");
    assert!(lines[2].ends_with("-"), "{text}");
}

#[tokio::test]
async fn worktree_column_shows_a_linked_worktree() {
    let Some(env) = repo() else { return };
    git(&env.root, &["branch", "feat"]);
    let linked = env.tmp.path().join("wt-feat");
    git(&env.root, &["worktree", "add", linked.to_str().unwrap(), "feat"]);
    git(&env.root, &["branch", "plain"]);

    let rows = branches::list(&open(&env), "main", NOW).await.unwrap();
    assert!(rows.iter().find(|r| r.branch == "feat").unwrap().worktree.is_some());
    assert!(rows.iter().find(|r| r.branch == "plain").unwrap().worktree.is_none());

    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    commands_common::start(&mut front).await;
    let events = commands_common::command(&mut front, "branches", "").await;
    commands_common::finish(front, handle).await;
    assert!(commands_common::errors(&events).is_empty(), "{events:?}");
    let found = commands_common::findings(&events);
    assert_eq!(found.len(), 1, "{found:?}");
    let text = &found[0];
    assert!(row_line(text, "feat").contains("../wt-feat"), "{text}");
    assert!(row_line(text, "main").split_whitespace().nth(2).is_some_and(|w| w == "."), "{text}");
    assert!(row_line(text, "plain").split_whitespace().nth(1).is_some_and(|w| w == "-"), "{text}");
}

#[tokio::test]
async fn mark_column_shows_active_marks_and_hides_expired_ones() {
    let Some(env) = repo() else { return };
    for name in ["kept-timed", "kept-forever", "kept-expired", "unmarked"] {
        git(&env.root, &["branch", name]);
    }
    let git_ = open(&env);
    neverprune::set(&git_, "kept-timed", Mark::Until(1_900_000_000), "main").await.unwrap();
    neverprune::set(&git_, "kept-forever", Mark::Forever, "main").await.unwrap();
    neverprune::set(&git_, "kept-expired", Mark::Until(T0 + 100), "main").await.unwrap();

    let rows = branches::list(&git_, "main", NOW).await.unwrap();
    let marked = |name: &str| rows.iter().find(|r| r.branch == name).unwrap().mark;
    assert_eq!(marked("kept-timed"), Some(Mark::Until(1_900_000_000)));
    assert_eq!(marked("kept-forever"), Some(Mark::Forever));
    assert_eq!(marked("kept-expired"), None);
    assert_eq!(marked("unmarked"), None);
    let text = branches::render(&rows, "main", NOW);
    assert!(row_line(&text, "kept-timed").ends_with("until 2030-03-17 17:46 UTC"), "{text}");
    assert!(row_line(&text, "kept-forever").ends_with("until cleared"), "{text}");
    assert!(row_line(&text, "kept-expired").ends_with(" -"), "{text}");
    assert!(row_line(&text, "unmarked").ends_with(" -"), "{text}");
    assert!(row_line(&text, "main").ends_with(" -"), "{text}");

    let mut stale = rows.clone();
    stale.iter_mut().for_each(|r| r.mark = Some(Mark::Until(T0)));
    let text = branches::render(&stale, "main", NOW);
    assert!(!text.contains("until"), "an expired mark is not shown\n{text}");
}

#[tokio::test]
async fn row_cap_is_60_with_a_more_line() {
    let Some(env) = repo() else { return };
    for n in 0..65 {
        git(&env.root, &["branch", &format!("b{n:02}")]);
    }
    let rows = branches::list(&open(&env), "main", NOW).await.unwrap();
    assert_eq!(rows.len(), 66);
    assert_eq!(rows[0].branch, "main");
    let text = branches::render(&rows, "main", NOW);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1 + 60 + 1, "{text}");
    assert_eq!(lines[61], "(6 more not shown)");
    assert!(lines[60].starts_with("b"), "{text}");

    let exact: Vec<Row> = (0..60).map(|n| plain_row(&format!("x{n:02}"))).collect();
    let text = branches::render(&exact, "main", NOW);
    assert_eq!(text.lines().count(), 61);
    assert!(!text.contains("more not shown"), "{text}");
}

#[tokio::test]
async fn branches_command_outside_a_repository_says_so() {
    let env = commands_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    commands_common::start(&mut front).await;
    let events = commands_common::command(&mut front, "branches", "").await;
    commands_common::finish(front, handle).await;
    assert_eq!(commands_common::findings(&events), ["not a git repository"]);
    assert!(commands_common::errors(&events).is_empty(), "{events:?}");
}

struct StartScenario(&'static str);

impl Pipeline for StartScenario {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            let task = TaskPlan { id: "T0".into(), title: "add search".into(), write_set: vec![self.0.into()], ..Default::default() };
            let plan = Plan { decisions: Vec::new(), understanding: "Add Search Support".into(), tasks: vec![task] };
            if let Err(reason) = policy.plan_start(t, &plan).await {
                t.io().emit(Event::Error { message: reason }).await;
            }
            Ok(())
        })
    }
}

/// Runs `plan_start` for a plan writing `path`; returns the session id, the turn events and the `/branches` text.
async fn plan_start_run(env: &loop_common::Env, protect_default: bool, path: &'static str) -> (String, Vec<Event>, String) {
    kit::configure(&env.home(), false, "", Some(json!({"git":{
        "commit":"per_task","push":"never","dirty_tree":"continue","protect_default":protect_default
    }})));
    let opened = kit::open(&env.home(), &env.root, ScriptedProvider::new(vec![]), kit::standard(2, 0.9), vec![],
        Approvals::DenyAll, move |b| { b.pipeline(Arc::new(StartScenario(path))); });
    let (mut front, handle) = (opened.front, opened.handle);
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let (session, _) = loop_common::started(&mut front).await;
        let events = loop_common::run_turn(&mut front, "execute").await;
        let shown = commands_common::findings(&commands_common::command(&mut front, "branches", "").await);
        (session.0, events, shown.join("\n"))
    })
    .await
    .expect("plan_start scenario timed out");
    loop_common::finish(front, handle).await;
    outcome
}

#[tokio::test]
async fn plan_start_records_the_owner_on_a_new_branch() {
    let env = loop_common::Env::new();
    if !init(&env.root) {
        return;
    }
    let (session, events, shown) = plan_start_run(&env, false, "src/search.rs").await;
    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
    let branch = "feat/add-search-support";
    assert_eq!(git(&env.root, &["branch", "--show-current"]), branch);
    let owner = git(&env.root, &["config", "--local", "--get", &format!("branch.{branch}.teffOwner")]);
    assert_eq!(owner.len(), 8);
    assert_eq!(owner, session.chars().take(8).collect::<String>());
    let line = row_line(&shown, branch);
    assert!(line.contains(&owner), "{shown}");
    assert!(shown.contains(&format!("{branch} *")), "{shown}");
    let main = row_line(&shown, "main");
    assert!(!main.contains(&owner), "{shown}");
    let none = raw(&env.root, &["config", "--local", "--get", "branch.main.teffOwner"]);
    assert!(!none.status.success(), "the default branch has no owner");
}

fn protect_harness(git: Value, branch: &str) -> policy_common::Harness {
    let mut h = policy_common::Harness::new();
    std::fs::write(h.root.join(".teff/workflow.json"), json!({"git":git}).to_string()).unwrap();
    set_head(&h.root, branch);
    let p = prepare_in(TeffHome::at(h.home()), &h.root).unwrap();
    h.policy = Policy::from_prepared(&p);
    h.policy.set_lists(&[], &[], &["shell(*)"]);
    h.policy.set_git_push("auto");
    h
}

fn set_head(dir: &Path, branch: &str) {
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
}

async fn verdict(h: &policy_common::Harness, mode: PermissionMode, command: &str) -> Verdict {
    policy_common::check(&h.policy, mode, &[policy_common::shell(command)], "shell", &h.root, &json!({})).await
}

const MODES: [PermissionMode; 3] = [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo];

#[tokio::test]
async fn protect_default_denies_commit_merge_cherry_pick_pull_on_the_default_branch() {
    let h = protect_harness(json!({"protect_default":true}), "main");
    for mode in MODES {
        for command in [
            "git commit -m x",
            "git merge feat",
            "git cherry-pick abc123",
            "git pull",
            "git revert HEAD",
            "git am patch.mbox",
            "git -c user.name=x commit -m y",
            "git -C . commit -m z",
            "git status; git commit -m w",
        ] {
            let v = verdict(&h, mode, command).await;
            assert_eq!(v, Verdict::Deny { reason: REASON.into() }, "{mode:?} {command}");
        }
        for command in ["git status", "git log -1", "git diff", "git switch -c feat/x", "git branch feat/y"] {
            let v = verdict(&h, mode, command).await;
            assert!(policy_common::is_allow(&v), "{mode:?} {command}: {v:?}");
        }
        let v = verdict(&h, mode, "git push origin HEAD:main").await;
        assert!(!matches!(v, Verdict::Deny { .. }), "{mode:?} git push: {v:?}");
    }
}

#[tokio::test]
async fn protect_default_allows_commit_on_a_feature_branch_and_when_the_key_is_off() {
    let h = protect_harness(json!({"protect_default":true}), "feat/x");
    for mode in MODES {
        for command in ["git commit -m x", "git merge main", "git cherry-pick abc123", "git pull", "git revert HEAD", "git am patch.mbox"] {
            let v = verdict(&h, mode, command).await;
            assert!(policy_common::is_allow(&v), "{mode:?} {command}: {v:?}");
        }
    }
    for json in [json!({"protect_default":false}), json!({})] {
        let h = protect_harness(json, "main");
        for mode in MODES {
            for command in ["git commit -m x", "git merge feat", "git pull", "git switch main && git commit -m y"] {
                let v = verdict(&h, mode, command).await;
                assert!(policy_common::is_allow(&v), "{mode:?} {command}: {v:?}");
            }
        }
    }
    let h = protect_harness(json!({"protect_default":true}), "feat/x");
    for mode in MODES {
        let v = verdict(&h, mode, "git switch -c other main && git commit -m x").await;
        assert!(policy_common::is_allow(&v), "{mode:?}: {v:?}");
    }
}

#[tokio::test]
async fn protect_default_denies_switch_then_commit_in_one_command_and_honours_dash_c() {
    let h = protect_harness(json!({"protect_default":true}), "feat/x");
    for mode in MODES {
        for command in [
            "git switch main && git commit -m x",
            "git checkout main; git commit -m x",
            "git switch main && git pull",
            "git -C . switch main && git merge feat",
            "git status && git switch main && git status && git cherry-pick abc",
        ] {
            let v = verdict(&h, mode, command).await;
            assert_eq!(v, Verdict::Deny { reason: REASON.into() }, "{mode:?} {command}");
        }
        for command in ["git switch feat/y && git commit -m x", "git commit -m x && git switch main", "git switch main"] {
            let v = verdict(&h, mode, command).await;
            assert!(policy_common::is_allow(&v), "{mode:?} {command}: {v:?}");
        }
    }

    set_head(&h.outside, "main");
    set_head(&h.root.join("sub-main"), "main");
    std::fs::create_dir_all(h.root.join("sub-main/deeper")).unwrap();
    for mode in MODES {
        for command in [
            "git -C ../outside commit -m x",
            "git -C sub-main commit -m x",
            "git -C sub-main/deeper commit -m x",
            "git -C sub-main -c user.name=x pull",
            "git -C sub-main -C deeper commit -m x",
        ] {
            let v = verdict(&h, mode, command).await;
            assert_eq!(v, Verdict::Deny { reason: REASON.into() }, "{mode:?} {command}");
        }
    }

    let h = protect_harness(json!({"protect_default":true}), "main");
    set_head(&h.root.join("sub-feat"), "feat/z");
    for mode in MODES {
        let v = verdict(&h, mode, "git -C sub-feat commit -m x").await;
        assert!(policy_common::is_allow(&v), "{mode:?}: {v:?}");
        let v = verdict(&h, mode, "git commit -m x").await;
        assert_eq!(v, Verdict::Deny { reason: REASON.into() }, "{mode:?}");
    }
}

#[tokio::test]
async fn plan_start_branches_a_docs_plan_when_protect_default_is_on() {
    for (protect_default, expected) in [(false, "main"), (true, "feat/add-search-support")] {
        let env = loop_common::Env::new();
        if !init(&env.root) {
            return;
        }
        let (_, events, shown) = plan_start_run(&env, protect_default, "docs/guide.md").await;
        assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), expected, "protect_default {protect_default}");
        assert_eq!(shown.contains("feat/add-search-support"), protect_default, "{shown}");
        let owned = raw(&env.root, &["config", "--local", "--get-regexp", "teffowner"]);
        assert_eq!(owned.status.success(), protect_default);
    }
}

#[test]
fn branch_templates_become_kind_globs() {
    use teff_core::config::Git as GitCfg;
    use teff_core::git::branch_kind::{BranchKind, classify, is_unit_glob, push_allowed, template_glob};

    assert_eq!(template_glob("integ/${plan.id}-${wave.id}").as_deref(), Some("integ/*-*"));
    assert_eq!(template_glob("u/${wave.id}/${unit.id}").as_deref(), Some("u/*/*"));
    assert_eq!(template_glob("plain").as_deref(), Some("plain"));
    for none in ["", "${plan.id}", "${a}${b}", "x${unterminated"] {
        assert_eq!(template_glob(none), None, "{none:?}");
    }

    let cfg = GitCfg { integ_branch: "release/${plan.id}/${wave.id}".into(), unit_branch: "work/${unit.id}".into(), ..GitCfg::default() };
    assert_eq!(classify(&cfg, "release/p1/W1"), BranchKind::Integ);
    assert_eq!(classify(&cfg, "integ/anything"), BranchKind::Integ);
    assert_eq!(classify(&cfg, "work/T1"), BranchKind::Unit);
    assert!(is_unit_glob(&cfg, "work/T1") && is_unit_glob(&cfg, "feat/x") && !is_unit_glob(&cfg, "release/p1/W1"));
    assert_eq!(classify(&cfg, "main"), BranchKind::Main);
    assert!(!push_allowed(&cfg, classify(&cfg, "release/p1/W1")));
    let mut pushing = cfg.clone();
    pushing.push_kinds.integ = true;
    assert!(push_allowed(&pushing, classify(&pushing, "release/p1/W1")));

    // The default templates fall under the default globs already.
    let defaults = GitCfg::default();
    assert_eq!(classify(&defaults, "integ/p1-W1"), BranchKind::Integ);
    assert_eq!(classify(&defaults, "u/W1/T1"), BranchKind::Unit);
}
