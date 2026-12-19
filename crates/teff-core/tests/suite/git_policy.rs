use crate::workflow_kit as kit;
use crate::loop_common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::git::Git;
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::protocol::{ApprovalDecision, Event, Op, Role};
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_core::workflow::{GitFlow, RoutedTask, TaskReport, WorkflowState};
use teff_gate::plan::{Plan, TaskPlan};

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().into()
}

fn repo() -> Option<Env> {
    let env = Env::new();
    let output = match Command::new("git")
        .arg("-C")
        .arg(&env.root)
        .args(["init", "-b", "main"])
        .output()
    {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skip: git absent");
            return None;
        }
        Err(e) => panic!("git init: {e}"),
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if ["(NULL)", "1326", "denied", "Permission denied"]
            .iter()
            .any(|s| error.contains(s))
        {
            eprintln!("default taken: git tests not run in sandbox: {error}");
            return None;
        }
        panic!("git init: {error}");
    }
    git(&env.root, &["config", "user.name", "Test"]);
    git(&env.root, &["config", "user.email", "test@example.invalid"]);
    git(&env.root, &["config", "core.autocrlf", "false"]);
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    // The ignore line teff writes for its store is committed with the project, so the tree starts clean.
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(env.root.join(".teff/.gitignore"), "state/\n").unwrap();
    git(&env.root, &["add", "initial.rs", ".teff/.gitignore"]);
    git(&env.root, &["commit", "-m", "chore: initial"]);
    Some(env)
}

struct Scenario {
    plan: Plan,
    writes: bool,
    failed_last: bool,
}

impl Pipeline for Scenario {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        _: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            assert!(t.get::<WorkflowState>().is_some());
            if let Err(reason) = policy.plan_start(t, &self.plan).await {
                t.io().emit(Event::Error { message: reason }).await;
                return Ok(());
            }
            let mut reports = Vec::new();
            for (i, task) in self.plan.tasks.iter().enumerate() {
                if self.writes {
                    for path in &task.write_set {
                        let path = t.shared().root.join(path);
                        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                        std::fs::write(path, format!("changed {i}\n")).unwrap();
                    }
                }
                let report = TaskReport {
                    ok: !(self.failed_last && i + 1 == self.plan.tasks.len()),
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

fn scenario(paths: &[&str]) -> Scenario {
    Scenario {
        plan: Plan {
            decisions: Vec::new(),
            understanding: "Add Search Support".into(),
            tasks: paths
                .iter()
                .enumerate()
                .map(|(i, p)| TaskPlan {
                    id: format!("T{i}"),
                    title: "add search".into(),
                    write_set: vec![p.to_string()],
                    ..Default::default()
                })
                .collect(),
        },
        writes: true,
        failed_last: false,
    }
}

async fn run(
    env: &Env,
    workflow: Value,
    scenario: Scenario,
    extra: impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static,
) -> (Vec<Event>, ScriptedProvider) {
    configure(&env.home(), false, "", Some(workflow));
    let provider = ScriptedProvider::new(vec![
        done("feat: add search");
        scenario.plan.tasks.len() * 2
    ]);
    let o = open(
        &env.home(),
        &env.root,
        provider.clone(),
        standard(2, 0.9),
        vec![],
        Approvals::DenyAll,
        move |b| {
            b.pipeline(Arc::new(scenario));
            extra(b);
        },
    );
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "execute").await;
    finish(front, handle).await;
    (events, provider)
}

fn policy(commit: &str) -> Value {
    json!({"git":{"commit":commit, "push":"never", "dirty_tree":"continue", "push_kinds":{"unit":true}}})
}

fn commits(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, Event::Commit { .. }))
        .count()
}

#[tokio::test]
async fn feature_and_docs_land_on_the_right_branch_and_only_write_set_is_staged() {
    for (path, branch) in [
        ("src/search.rs", "feat/add-search-support"),
        ("docs/guide.md", "main"),
    ] {
        let Some(env) = repo() else { return };
        std::fs::write(env.root.join("initial.rs"), "unrelated\n").unwrap();
        let (events, _) = run(&env, policy("per_task"), scenario(&[path]), |_| {}).await;
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(commits(&events), 1, "{events:?}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), branch);
        assert_eq!(git(&env.root, &["diff", "--cached", "--name-only"]), "");
        assert_eq!(git(&env.root, &["diff", "--name-only"]), "initial.rs");
        let body = git(&env.root, &["log", "-1", "--format=%B"]);
        assert_eq!(body, "feat: add search");
        assert_eq!(body.lines().count(), 1);
    }
}

#[tokio::test]
async fn commit_modes_success_filter_no_changes_and_disabled_policy() {
    for (mode, failed, writes, enabled, count) in [
        ("per_task", false, true, true, 2),
        ("per_plan", false, true, true, 1),
        ("manual", false, true, true, 0),
        ("per_task", true, true, true, 1),
        ("per_plan", true, true, true, 1),
        ("per_task", false, false, true, 0),
        ("per_task", false, true, false, 0),
    ] {
        let Some(env) = repo() else { return };
        let mut s = scenario(&["a.rs", "b.rs"]);
        s.writes = writes;
        s.failed_last = failed;
        let mut w = policy(mode);
        w["git"]["enabled"] = json!(enabled);
        let (events, _) = run(&env, w, s, |_| {}).await;
        assert_eq!(
            commits(&events),
            count,
            "{mode} {failed} {writes} {enabled}: {events:?}"
        );
        if mode == "per_plan" && failed {
            assert_eq!(
                git(&env.root, &["show", "--format=", "--name-only", "HEAD"]),
                "a.rs"
            );
        }
    }
}

#[tokio::test]
async fn branch_clashes_missing_kind_pattern_and_existing_branch() {
    for existing in [false, true] {
        let Some(env) = repo() else { return };
        git(&env.root, &["branch", "feat/add-search-support"]);
        if existing {
            git(&env.root, &["switch", "-c", "work"]);
        }
        let (events, _) = run(&env, policy("manual"), scenario(&["a.rs"]), |_| {}).await;
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(
            git(&env.root, &["branch", "--show-current"]),
            if existing {
                "work"
            } else {
                "feat/add-search-support-2"
            }
        );
    }
    let Some(env) = repo() else { return };
    let mut w = policy("manual");
    w["git"]["on_base"] = json!([]);
    let (events, _) = run(&env, w, scenario(&["a.md"]), |_| {}).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(
        git(&env.root, &["branch", "--show-current"]),
        "feat/add-search-support"
    );
}

#[tokio::test]
async fn dirty_ask_denies_stash_cleans_and_continue_keeps_changes() {
    for rule in ["ask", "stash", "continue"] {
        let Some(env) = repo() else { return };
        std::fs::write(env.root.join("initial.rs"), "dirty\n").unwrap();
        std::fs::write(env.root.join("untracked.rs"), "new\n").unwrap();
        let mut w = policy("manual");
        w["git"]["dirty_tree"] = json!(rule);
        let (events, _) = run(&env, w, scenario(&["a.rs"]), |_| {}).await;
        if rule == "ask" {
            assert!(
                errors(&events).iter().any(|s| s.contains("uncommitted")),
                "{events:?}"
            );
            assert!(!env.root.join("a.rs").exists());
        } else if rule == "stash" {
            assert_eq!(
                std::fs::read_to_string(env.root.join("initial.rs")).unwrap(),
                "initial\n"
            );
            assert!(!env.root.join("untracked.rs").exists());
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, Event::Status { verb, .. } if verb == "stash"))
            );
        } else {
            assert_eq!(
                std::fs::read_to_string(env.root.join("initial.rs")).unwrap(),
                "dirty\n"
            );
        }
    }
}

#[tokio::test]
async fn hook_denial_branch_and_subject_rewrites_are_enforced() {
    for (action, reply, count, branch) in [
        (
            "commit",
            json!({"decision":"deny", "reason":"blocked"}),
            0,
            "feat/add-search-support",
        ),
        (
            "branch",
            json!({"input":{"branch":"custom/search"}}),
            1,
            "custom/search",
        ),
        (
            "commit",
            json!({"input":{"message":"fix: renamed"}}),
            1,
            "feat/add-search-support",
        ),
        (
            "commit",
            json!({"input":{"message":"feat: generated"}}),
            0,
            "feat/add-search-support",
        ),
        ("branch", json!({"decision":"deny"}), 0, "main"),
    ] {
        let Some(env) = repo() else { return };
        let (events, _) = run(&env, policy("per_task"), scenario(&["a.rs"]), move |b| {
            b.hook(FnHook::new(
                "git-policy-test",
                &[HookKind::PreGit],
                move |ev| {
                    if matches!(ev, HookEvent::PreGit { action: a, .. } if a == action) {
                        serde_json::from_value(reply.clone()).unwrap()
                    } else {
                        HookReply::default()
                    }
                },
            ));
        })
        .await;
        assert_eq!(commits(&events), count, "{events:?}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), branch);
        if action == "commit" && count == 0 {
            assert!(events.iter().any(|e| matches!(e, Event::Denied { .. })));
        }
        if events
            .iter()
            .any(|e| matches!(e, Event::Commit { subject, .. } if subject == "fix: renamed"))
        {
            assert_eq!(
                git(&env.root, &["log", "-1", "--format=%B"]),
                "fix: renamed"
            );
        }
    }
}

#[tokio::test]
async fn runner_handles_untracked_deletions_renames_detached_and_refuses_staged_outsiders() {
    let Some(env) = repo() else { return };
    let project = teff_store::project::discover(&env.root).unwrap();
    let runner = Git::open(&env.root, &project).unwrap();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    std::fs::write(env.root.join("src/a file.rs"), "new").unwrap();
    assert_eq!(
        runner.changed(&["src/".into()]).await.unwrap(),
        ["src/a file.rs"]
    );
    runner
        .commit(&["src/a file.rs".into()], "feat: add file")
        .await
        .unwrap();
    std::fs::remove_file(env.root.join("src/a file.rs")).unwrap();
    assert_eq!(
        runner.changed(&["src/a file.rs".into()]).await.unwrap(),
        ["src/a file.rs"]
    );
    runner
        .commit(&["src/a file.rs".into()], "fix: remove file")
        .await
        .unwrap();
    std::fs::write(env.root.join("outside.rs"), "outside").unwrap();
    git(&env.root, &["add", "outside.rs"]);
    std::fs::write(env.root.join("own.rs"), "own").unwrap();
    assert!(
        runner
            .commit(&["own.rs".into()], "feat: own")
            .await
            .is_err()
    );
    assert_eq!(
        git(&env.root, &["diff", "--cached", "--name-only"]),
        "outside.rs"
    );
    assert!(runner.run(&["reset", "--hard"]).await.is_err());
    assert!(runner.changed(&["../".into()]).await.is_err());
    git(&env.root, &["switch", "--detach"]);
    assert_eq!(runner.current_branch().await.unwrap(), None);
    assert!(!std::fs::read_dir(&env.root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".teff-message-")
    }));
}

#[tokio::test]
async fn push_policies_protection_approval_and_git_command() {
    for (push, protected, allow, expected) in [
        ("never", false, false, false),
        ("auto", false, false, true),
        ("ask", false, true, true),
        ("ask", false, false, false),
        ("auto", true, false, false),
        ("auto", true, true, true),
    ] {
        let Some(env) = repo() else { return };
        let remote = env.tmp.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "--bare"]);
        git(
            &env.root,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        let mut w = policy("per_task");
        w["git"]["push"] = json!(push);
        w["git"]["protect"] = if protected {
            json!(["feat/add-search-support"])
        } else {
            json!([])
        };
        configure(&env.home(), false, "", Some(w));
        let s = scenario(&["a.rs"]);
        let o = open(
            &env.home(),
            &env.root,
            ScriptedProvider::new(vec![done("feat: add search")]),
            standard(2, 0.9),
            vec![],
            Approvals::Interactive,
            move |b| {
                b.pipeline(Arc::new(s));
            },
        );
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        prompt(&mut front, "execute").await;
        let mut asked = 0;
        loop {
            match next_event(&mut front).await {
                Event::ApprovalRequested {
                    request, action, ..
                } => {
                    assert!(action.starts_with("push "));
                    asked += 1;
                    approve(
                        &mut front,
                        &request,
                        if allow {
                            ApprovalDecision::AllowOnce
                        } else {
                            ApprovalDecision::Deny
                        },
                    )
                    .await;
                }
                Event::TurnEnded { .. } => break,
                _ => {}
            }
        }
        assert_eq!(
            asked,
            usize::from(push == "ask" || (push == "auto" && protected))
        );
        assert_eq!(
            raw(
                &remote,
                &[
                    "rev-parse",
                    "--verify",
                    "refs/heads/feat/add-search-support"
                ]
            )
            .status
            .success(),
            expected
        );
        front
            .ops
            .send(Op::SlashCommand {
                name: "git".into(),
                args: String::new(),
            })
            .await
            .unwrap();
        let lines = until(
            &mut front,
            |e| matches!(e, Event::Text { text, .. } if text.contains("policy commit")),
        )
        .await;
        let text = texts(&lines).join("\n");
        assert!(
            text.contains("branch feat/add-search-support (base main)")
                && text.contains("pending ")
                && text.contains("changes 0 files uncommitted"),
            "{text}"
        );
        finish(front, handle).await;
    }
}

#[tokio::test]
async fn a_rejected_push_reports_its_error_line_and_is_not_forced() {
    let Some(env) = repo() else { return };
    let remote = env.tmp.path().join("remote.git");
    std::fs::create_dir(&remote).unwrap();
    git(&remote, &["init", "--bare"]);
    git(&env.root, &["remote", "add", "origin", remote.to_str().unwrap()]);
    // the remote already holds a commit on the branch that the plan's branch does not contain
    git(&env.root, &["checkout", "-b", "diverge"]);
    std::fs::write(env.root.join("other.rs"), "other\n").unwrap();
    git(&env.root, &["add", "other.rs"]);
    git(&env.root, &["commit", "-m", "chore: diverge"]);
    git(&env.root, &["push", "origin", "diverge:feat/add-search-support"]);
    git(&env.root, &["checkout", "main"]);
    git(&env.root, &["branch", "-D", "diverge"]);
    let before = git(&remote, &["rev-parse", "refs/heads/feat/add-search-support"]);

    let mut w = policy("per_task");
    w["git"]["push"] = json!("auto");
    w["git"]["protect"] = json!([]);
    let (events, _) = run(&env, w, scenario(&["a.rs"]), |_| {}).await;

    let errors: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("error:") || errors[0].contains("rejected"), "{}", errors[0]);
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/feat/add-search-support"]), before);
}

#[tokio::test]
async fn dirty_ask_accepts_and_non_repository_command_is_registered() {
    let Some(env) = repo() else { return };
    std::fs::write(env.root.join("initial.rs"), "dirty").unwrap();
    let mut w = policy("manual");
    w["git"]["dirty_tree"] = json!("ask");
    configure(&env.home(), false, "", Some(w));
    let o = open(
        &env.home(),
        &env.root,
        ScriptedProvider::new(vec![]),
        standard(2, 0.9),
        vec![],
        Approvals::Interactive,
        |b| {
            b.pipeline(Arc::new(scenario(&["a.rs"])));
        },
    );
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "execute").await;
    let events = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    if let Event::ApprovalRequested {
        request,
        action,
        reason,
        ..
    } = events.last().unwrap()
    {
        assert!(action.contains("1 uncommitted files"));
        assert_eq!(reason, "continue?");
        approve(&mut front, request, ApprovalDecision::AllowOnce).await;
    }
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(env.root.join("a.rs").exists());
    finish(front, handle).await;
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let o = open(
        &env.home(),
        &env.root,
        ScriptedProvider::new(vec![]),
        standard(2, 0.9),
        vec![],
        Approvals::DenyAll,
        |_| {},
    );
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    front
        .ops
        .send(Op::SlashCommand {
            name: "git".into(),
            args: String::new(),
        })
        .await
        .unwrap();
    let events = until(
        &mut front,
        |e| matches!(e, Event::Text { text, .. } if text.contains("git policy inactive")),
    )
    .await;
    assert!(texts(&events).contains(&"not a git repository; git policy inactive".into()));
    finish(front, handle).await;
}

#[tokio::test]
async fn sign_commits_signs_the_task_commit() {
    let Some(env) = repo() else { return };
    // A signer that cannot run makes `-S` fail, so a refused commit shows the flag was passed.
    git(&env.root, &["config", "commit.gpgsign", "false"]);
    git(&env.root, &["config", "gpg.program", "teff-no-such-signer"]);
    let head = git(&env.root, &["rev-parse", "HEAD"]);
    let mut signed = policy("per_task");
    signed["git"]["sign_commits"] = json!(true);
    let (events, _) = run(&env, signed, scenario(&["src/a.rs"]), |_| {}).await;
    assert_eq!(commits(&events), 0, "{events:?}");
    assert!(!errors(&events).is_empty(), "{events:?}");
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), head);

    let Some(env) = repo() else { return };
    git(&env.root, &["config", "gpg.program", "teff-no-such-signer"]);
    let (events, _) = run(&env, policy("per_task"), scenario(&["src/a.rs"]), |_| {}).await;
    assert_eq!(commits(&events), 1, "{events:?}");
}

struct Pusher {
    branches: Vec<String>,
    tag: String,
}

impl Pipeline for Pusher {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            if let Err(e) = policy.push_wave(t, &self.branches, &self.tag).await {
                t.io().emit(Event::Error { message: e.to_string() }).await;
            }
            Ok(())
        })
    }
}

/// Reports what `push_wave_report` and `pre_git` answer, as one text event.
struct Reporter {
    branches: Vec<String>,
    tag: String,
}

impl Pipeline for Reporter {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            let pushed = match policy.push_wave_report(t, &self.branches, &self.tag).await {
                Ok(skipped) => format!("skipped: {}", skipped.join(" | ")),
                Err(e) => format!("error: {e}"),
            };
            let merge = match policy.pre_git(t, "merge", &["merge", "--no-ff"]).await {
                Ok(()) => "merge: ok".to_string(),
                Err(reason) => format!("merge: denied: {reason}"),
            };
            let tag = match policy.pre_git(t, "tag", &["tag", "wave-p1-W1"]).await {
                Ok(()) => "tag: ok".to_string(),
                Err(reason) => format!("tag: denied: {reason}"),
            };
            for text in [pushed, merge, tag] {
                t.io().emit(Event::Text { kind: teff_core::protocol::TextKind::Finding, text, done: true }).await;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn push_wave_report_names_every_ref_that_was_not_pushed_and_pre_git_gives_the_hook_reason() {
    for (push, integ, expected) in [
        ("auto", true, "skipped: "),
        ("auto", false, "skipped: integ/p1-W1: workflow.git.push_kinds.integ is false"),
        ("never", true, "skipped: integ/p1-W1: workflow.git.push = never | main: workflow.git.push = never | wave-p1-W1: workflow.git.push = never"),
    ] {
        let Some(env) = repo() else { return };
        let origin = env.tmp.path().join("origin.git");
        git(&env.root, &["init", "--bare", "-b", "main", &origin.to_string_lossy()]);
        git(&env.root, &["remote", "add", "origin", &origin.to_string_lossy()]);
        git(&env.root, &["branch", "integ/p1-W1"]);
        git(&env.root, &["tag", "wave-p1-W1"]);
        configure(
            &env.home(),
            false,
            "",
            Some(json!({"git":{"push":push, "protect":[], "dirty_tree":"continue",
                "push_kinds":{"integ":integ, "main":true, "tags":true}}})),
        );
        let provider = ScriptedProvider::new(vec![done("feat: unused")]);
        let reporter = Reporter { branches: vec!["integ/p1-W1".into(), "main".into()], tag: "wave-p1-W1".into() };
        let o = open(&env.home(), &env.root, provider, standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
            b.pipeline(Arc::new(reporter));
            b.hook(FnHook::new("deny-merge", &[HookKind::PreGit], |ev| {
                if matches!(ev, HookEvent::PreGit { action, .. } if action == "merge") {
                    serde_json::from_value(json!({"decision":"deny","reason":"merges into main need review"})).unwrap()
                } else {
                    HookReply::default()
                }
            }));
        });
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "execute").await;
        finish(front, handle).await;
        let said = texts(&events);
        assert!(said.contains(&expected.to_string()), "{push} {integ}: {said:?}");
        assert!(said.contains(&"merge: denied: merges into main need review".to_string()), "{said:?}");
        assert!(said.contains(&"tag: ok".to_string()), "{said:?}");
    }
}

#[tokio::test]
async fn push_wave_pushes_each_ref_by_its_kind_and_the_push_mode() {
    for (push, integ, tags, expected) in [
        ("auto", false, true, "refs/heads/main refs/tags/wave-p1-W1"),
        ("auto", true, true, "refs/heads/integ/p1-W1 refs/heads/main refs/tags/wave-p1-W1"),
        ("auto", true, false, "refs/heads/integ/p1-W1 refs/heads/main"),
        ("never", true, true, ""),
    ] {
        let Some(env) = repo() else { return };
        let origin = env.tmp.path().join("origin.git");
        git(&env.root, &["init", "--bare", "-b", "main", &origin.to_string_lossy()]);
        git(&env.root, &["remote", "add", "origin", &origin.to_string_lossy()]);
        git(&env.root, &["branch", "integ/p1-W1"]);
        git(&env.root, &["tag", "wave-p1-W1"]);
        configure(
            &env.home(),
            false,
            "",
            Some(json!({"git":{"push":push, "protect":[], "dirty_tree":"continue",
                "push_kinds":{"integ":integ, "main":true, "tags":tags}}})),
        );
        let provider = ScriptedProvider::new(vec![done("feat: unused")]);
        let pusher = Pusher { branches: vec!["main".into(), "integ/p1-W1".into()], tag: "wave-p1-W1".into() };
        let o = open(&env.home(), &env.root, provider, standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
            b.pipeline(Arc::new(pusher));
        });
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "execute").await;
        finish(front, handle).await;
        assert!(errors(&events).is_empty(), "{push} {integ} {tags}: {events:?}");
        let refs = git(&origin, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs.split_whitespace().collect::<Vec<_>>().join(" "), expected, "{push} {integ} {tags}");
    }
}

/// One task finished in a unit worktree (22/06): the policy commits it there, or says why not.
struct UnitDone {
    wt: std::path::PathBuf,
    deferred: Vec<String>,
    out: Arc<std::sync::Mutex<Option<Result<(), String>>>>,
}

impl Pipeline for UnitDone {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            let root = t.shared().root.clone();
            git(&root, &["worktree", "add", &self.wt.to_string_lossy(), "-b", "u/W1/T1", "main"]);
            std::fs::create_dir_all(self.wt.join("src")).unwrap();
            std::fs::write(self.wt.join("src/a.rs"), "unit\n").unwrap();
            let plan = scenario(&["src/a.rs"]).plan;
            let routed = RoutedTask { task: plan.tasks[0].clone(), role: Role::Implementor, difficulty: 0.0, confidence: 1.0, attempt: 1, fix: None };
            let report = TaskReport { ok: true, summary: String::new(), changed: vec!["src/a.rs".into()], review: None, gate: None, deferred: self.deferred.clone() };
            let project = teff_store::ProjectRef { id: String::new(), name: String::new(), root: self.wt.clone(), is_git: true };
            let unit = Git::open(&self.wt, &project).expect("a git project");
            let result = policy.unit_done(t, &plan, &routed, &report, &unit).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

async fn run_unit(env: &Env, workflow: Value, deferred: &[&str], extra: impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static) -> (Result<(), String>, Vec<Event>, std::path::PathBuf) {
    configure(&env.home(), false, "", Some(workflow));
    git(&env.root, &["config", "commit.gpgsign", "false"]);
    let wt = env.tmp.path().join("unit wt");
    let out = Arc::new(std::sync::Mutex::new(None));
    let pipeline = UnitDone { wt: wt.clone(), deferred: deferred.iter().map(|s| s.to_string()).collect(), out: out.clone() };
    let provider = ScriptedProvider::new(vec![done("feat: add search"); 4]);
    let o = open(&env.home(), &env.root, provider, standard(2, 0.9), vec![], Approvals::DenyAll, move |b| {
        b.pipeline(Arc::new(pipeline));
        extra(b);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "execute").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take().expect("the unit finished");
    (result, events, wt)
}

#[tokio::test]
async fn a_unit_commits_in_its_worktree_through_the_policy_with_a_lineage_row() {
    let Some(env) = repo() else { return };
    let (result, events, wt) = run_unit(&env, policy("per_task"), &[], |_| {}).await;
    assert_eq!(result, Ok(()), "{events:?}");
    assert_eq!(commits(&events), 1, "{events:?}");
    assert_eq!(git(&wt, &["log", "-1", "--format=%s"]), "feat: add search", "the policy's subject, not a fixed one");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    assert_eq!(git(&wt, &["branch", "--show-current"]), "u/W1/T1");
    assert_eq!(git(&env.root, &["rev-list", "--count", "main"]), "1", "the main tree's branch is untouched");

    let sha = git(&wt, &["rev-parse", "HEAD"]);
    let db = env.db();
    let mut rows = Vec::new();
    for _ in 0..200 {
        rows = db.read(|c| {
            let mut q = c.prepare("SELECT branch, subject FROM commits WHERE sha = ?1")?;
            Ok(q.query_map([&sha], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?)
        }).unwrap();
        if !rows.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(rows, vec![("u/W1/T1".to_string(), "feat: add search".to_string())], "the commits lineage row is written");
}

#[tokio::test]
async fn a_pre_git_deny_stops_the_unit_with_the_hooks_reason() {
    let Some(env) = repo() else { return };
    let (result, events, wt) = run_unit(&env, policy("per_task"), &[], |b| {
        b.hook(FnHook::new("deny-commit", &[HookKind::PreGit], |ev| {
            if matches!(ev, HookEvent::PreGit { action, .. } if action == "commit") {
                serde_json::from_value(json!({"decision": "deny", "reason": "no commits today"})).unwrap()
            } else {
                HookReply::default()
            }
        }));
    })
    .await;
    let why = result.expect_err("a denied commit stops the unit");
    assert!(why.contains("no commits today"), "{why}");
    assert_eq!(commits(&events), 0, "{events:?}");
    assert_eq!(git(&wt, &["rev-list", "--count", "HEAD"]), "1", "nothing was committed in the worktree");
}

#[tokio::test]
async fn a_unit_with_a_deferred_check_is_not_committed() {
    let Some(env) = repo() else { return };
    let (result, events, wt) = run_unit(&env, policy("per_task"), &["cargo test"], |_| {}).await;
    let why = result.expect_err("a deferred check holds the unit back");
    assert!(why.contains("deferred") && why.contains("cargo test"), "{why}");
    assert_eq!(commits(&events), 0, "{events:?}");
    assert_eq!(git(&wt, &["rev-list", "--count", "HEAD"]), "1");
}

#[tokio::test]
async fn a_unit_is_committed_only_under_the_per_task_setting() {
    for mode in ["per_plan", "manual"] {
        let Some(env) = repo() else { return };
        let (result, events, wt) = run_unit(&env, policy(mode), &[], |_| {}).await;
        let why = result.expect_err("the setting says teff does not commit this task");
        assert!(why.contains(mode), "{why}");
        assert_eq!(commits(&events), 0, "{mode}: {events:?}");
        assert_eq!(git(&wt, &["rev-list", "--count", "HEAD"]), "1", "{mode}");
    }
}
