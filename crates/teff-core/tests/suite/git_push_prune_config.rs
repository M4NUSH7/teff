use crate::policy_common;
use crate::workflow_kit as kit;
use crate::loop_common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_core::config::{self, DEFAULT_WORKFLOW_JSON, Target, Workflow};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::git::branch_kind::{BranchKind, classify, head_branch, push_allowed};
use teff_core::permission::Verdict;
use teff_core::policy::Policy;
use teff_core::protocol::{Event, PermissionMode, Role};
use teff_core::session::{Approvals, prepare_in};
use teff_core::testing::ScriptedProvider;
use teff_core::workflow::{GitFlow, RoutedTask, TaskReport};
use teff_gate::plan::{Plan, TaskPlan};
use teff_store::TeffHome;

#[test]
fn defaults_push_main_and_tags_only() {
    let cfg = Workflow::default().git;
    let parsed: Workflow = serde_json::from_str(DEFAULT_WORKFLOW_JSON).unwrap();
    assert_eq!(parsed.git, cfg);
    assert!(push_allowed(&cfg, BranchKind::Main));
    assert!(cfg.push_kinds.tags);
    for kind in [BranchKind::Unit, BranchKind::Base, BranchKind::Integ] {
        assert!(!push_allowed(&cfg, kind));
    }
    assert_eq!(cfg.kinds.unit, ["feat/*", "fix/*", "refactor/*", "docs/*", "chore/*", "u/*"]);
    assert_eq!(cfg.kinds.base, ["wave/*"]);
    assert_eq!(cfg.kinds.integ, ["integ/*"]);
    assert_eq!(cfg.prune.unit, "after_wave_merge");
    assert_eq!(cfg.prune.base, "after_main_merge");
    assert_eq!(cfg.prune.integ, "after_main_merge");
    assert!(!cfg.protect_default);
    let partial: Workflow = serde_json::from_value(json!({"git":{"push_kinds":{"unit":true}}})).unwrap();
    assert!(partial.git.push_kinds.unit && partial.git.push_kinds.main && partial.git.push_kinds.tags);
    assert!(!partial.git.push_kinds.base && !partial.git.push_kinds.integ);
}

#[test]
fn project_json_overrides_global_per_key_and_lists_replace() {
    let h = policy_common::Harness::new();
    let home = TeffHome::at(h.home());
    std::fs::write(home.workflow_json(), json!({"git":{
        "push_kinds":{"unit":true,"base":true,"tags":false},
        "kinds":{"unit":["global/*"],"base":["waves/*"]},
        "prune":{"unit":"never","base":"never"},"protect_default":true
    }}).to_string()).unwrap();
    std::fs::write(h.root.join(".teff/workflow.json"), json!({"git":{
        "push_kinds":{"unit":false},"kinds":{"unit":["project/*"]},
        "prune":{"base":"after_wave_merge"}
    }}).to_string()).unwrap();
    let p = prepare_in(home, &h.root).unwrap();
    let cfg = p.settings.workflow.git;
    assert!(!cfg.push_kinds.unit && cfg.push_kinds.base && !cfg.push_kinds.tags);
    assert!(cfg.push_kinds.main && !cfg.push_kinds.integ);
    assert_eq!(cfg.kinds.unit, ["project/*"]);
    assert_eq!(cfg.kinds.base, ["waves/*"]);
    assert_eq!(cfg.kinds.integ, ["integ/*"]);
    assert_eq!(cfg.prune.unit, "never");
    assert_eq!(cfg.prune.base, "after_wave_merge");
    assert_eq!(cfg.prune.integ, "after_main_merge");
    assert!(cfg.protect_default);
}

#[test]
fn rules_reject_a_bad_prune_value_and_a_non_bool_push_kind() {
    let h = policy_common::Harness::new();
    let p = prepare_in(TeffHome::at(h.home()), &h.root).unwrap();
    for target in [Target::Global, Target::Project] {
        for kind in ["unit", "base", "integ"] {
            let key = format!("workflow.git.prune.{kind}");
            assert!(config::set(&p.home, &p.project, &key, "always", target).is_err());
            for value in ["after_wave_merge", "after_main_merge", "never"] {
                config::set(&p.home, &p.project, &key, value, target).unwrap();
            }
        }
        for kind in ["unit", "base", "integ", "main", "tags"] {
            let key = format!("workflow.git.push_kinds.{kind}");
            assert!(config::set(&p.home, &p.project, &key, "yes", target).is_err());
            config::set(&p.home, &p.project, &key, "true", target).unwrap();
        }
        assert!(config::set(&p.home, &p.project, "workflow.git.protect_default", "yes", target).is_err());
        config::set(&p.home, &p.project, "workflow.git.protect_default", "true", target).unwrap();
    }
}

#[test]
fn classify_orders_main_integ_base_unit_and_sends_strays_to_unit() {
    let mut cfg = Workflow::default().git;
    for (branch, expected) in [
        ("main", BranchKind::Main), ("feat/a", BranchKind::Unit),
        ("fix/a", BranchKind::Unit), ("refactor/a", BranchKind::Unit),
        ("docs/a", BranchKind::Unit), ("chore/a", BranchKind::Unit),
        ("u/W1/a", BranchKind::Unit), ("wave/W1", BranchKind::Base),
        ("integ/W1", BranchKind::Integ), ("stray", BranchKind::Unit),
    ] {
        assert_eq!(classify(&cfg, branch), expected, "{branch}");
    }
    cfg.base = "trunk".into();
    cfg.kinds.integ = vec!["trunk".into(), "shared/*".into()];
    cfg.kinds.base = vec!["shared/*".into(), "other/*".into()];
    cfg.kinds.unit = vec!["*".into()];
    assert_eq!(classify(&cfg, "trunk"), BranchKind::Main);
    assert_eq!(classify(&cfg, "shared/a"), BranchKind::Integ);
    assert_eq!(classify(&cfg, "other/a"), BranchKind::Base);
    assert_eq!(classify(&cfg, "main"), BranchKind::Unit);
}

#[test]
fn head_branch_reads_a_normal_repo_a_worktree_and_a_detached_head() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    let head = root.join(".git/HEAD");
    std::fs::write(&head, "ref: refs/heads/u/W1/unit\n").unwrap();
    assert_eq!(head_branch(&root).as_deref(), Some("u/W1/unit"));
    std::fs::write(&head, "0123456789012345678901234567890123456789\n").unwrap();
    assert_eq!(head_branch(&root), None);
    let worktree = tmp.path().join("worktree");
    let metadata = tmp.path().join("metadata");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&metadata).unwrap();
    std::fs::write(metadata.join("HEAD"), "ref: refs/heads/wave/W1\r\n").unwrap();
    std::fs::write(worktree.join(".git"), "gitdir: ../metadata\n").unwrap();
    assert_eq!(head_branch(&worktree).as_deref(), Some("wave/W1"));
    std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", metadata.display())).unwrap();
    assert_eq!(head_branch(&worktree).as_deref(), Some("wave/W1"));
    std::fs::write(metadata.join("HEAD"), "0123456789012345678901234567890123456789\n").unwrap();
    assert_eq!(head_branch(&worktree), None);
    assert_eq!(head_branch(tmp.path()), None);
}

fn shell_harness(git: Value, branch: Option<&str>) -> policy_common::Harness {
    let mut h = policy_common::Harness::new();
    std::fs::write(h.root.join(".teff/workflow.json"), json!({"git":git}).to_string()).unwrap();
    if let Some(branch) = branch {
        std::fs::write(h.root.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    }
    let p = prepare_in(TeffHome::at(h.home()), &h.root).unwrap();
    h.policy = Policy::from_prepared(&p);
    h.policy.set_lists(&[], &[], &["shell(*)"]);
    h
}

/// A push the switches allow is External: the allow-list lets it through in Manual, every other mode asks.
fn assert_not_denied(v: &Verdict, mode: PermissionMode, what: &str) {
    if mode == PermissionMode::Manual {
        assert!(policy_common::is_allow(v), "{what}: {v:?}");
    } else {
        assert!(policy_common::is_ask(v), "{what}: {v:?}");
    }
}

async fn shell_verdict(h: &policy_common::Harness, mode: PermissionMode, command: &str) -> Verdict {
    policy_common::check(&h.policy, mode, &[policy_common::shell(command)], "shell", &h.root, &json!({})).await
}

fn assert_refusal(verdict: Verdict, reference: &str, kind: &str) {
    assert_eq!(verdict, Verdict::Deny {
        reason: format!("push of {reference} refused: workflow.git.push_kinds.{kind} is false; next: ask the user to allow it with /override, or set workflow.git.push_kinds.{kind} to true"),
    });
}

#[tokio::test]
async fn shell_push_of_a_unit_branch_is_denied_then_allowed_with_the_switch() {
    for enabled in [false, true] {
        let h = shell_harness(json!({"enabled":false,"push_kinds":{"unit":enabled}}), Some("u/W1/unit"));
        for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
            for (command, reference) in [
                ("git push", "u/W1/unit"),
                ("git push origin", "u/W1/unit"),
                ("git -C . -c color.ui=false push origin HEAD:feat/a", "feat/a"),
                ("git push origin refs/heads/u/W1/unit", "refs/heads/u/W1/unit"),
                ("git status; git push origin main HEAD:wave/W1", "wave/W1"),
            ] {
                let v = shell_verdict(&h, mode, command).await;
                if command.contains("wave/W1") {
                    assert_refusal(v, reference, "base");
                } else if enabled {
                    assert_not_denied(&v, mode, command);
                } else {
                    assert_refusal(v, reference, "unit");
                }
            }
            let v = shell_verdict(&h, mode, "git push origin HEAD:main").await;
            assert_not_denied(&v, mode, "git push origin HEAD:main");
        }
    }
    let h = shell_harness(json!({}), None);
    assert_not_denied(&shell_verdict(&h, PermissionMode::Yolo, "git push").await, PermissionMode::Yolo, "git push");
}

#[tokio::test]
async fn shell_push_of_tags_follows_the_tags_switch() {
    for tags in [false, true] {
        let h = shell_harness(json!({"push_kinds":{"tags":tags}}), Some("main"));
        for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
            for (command, reference) in [
                ("git push origin refs/tags/v1", "refs/tags/v1"),
                ("git push origin HEAD:refs/tags/v1", "refs/tags/v1"),
                ("git push origin tag v1", "v1"),
                ("git push --tags origin", "--tags"),
                ("git push origin --follow-tags", "--follow-tags"),
            ] {
                let v = shell_verdict(&h, mode, command).await;
                if tags {
                    assert_not_denied(&v, mode, command);
                } else {
                    assert_refusal(v, reference, "tags");
                }
            }
        }
    }
}

#[tokio::test]
async fn shell_push_all_is_denied_unless_every_branch_switch_is_on() {
    for disabled in [Some("unit"), Some("base"), Some("integ"), Some("main"), None] {
        let mut switches = json!({"unit":true,"base":true,"integ":true,"main":true});
        if let Some(kind) = disabled {
            switches[kind] = json!(false);
        }
        let h = shell_harness(json!({"push_kinds":switches}), Some("main"));
        for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
            let v = shell_verdict(&h, mode, "git push origin --all").await;
            if let Some(kind) = disabled {
                assert_refusal(v, "--all", kind);
                assert_refusal(shell_verdict(&h, mode, "git push --mirror origin").await, "--mirror", kind);
            } else {
                assert_not_denied(&v, mode, "git push origin --all");
            }
        }
    }
}

#[tokio::test]
async fn head_refspec_follows_the_current_branch() {
    let h = shell_harness(json!({}), Some("main"));
    for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        for command in ["git push -u origin HEAD", "git push origin @"] {
            assert_not_denied(&shell_verdict(&h, mode, command).await, mode, command);
        }
    }
    let h = shell_harness(json!({"push_kinds":{"unit":true,"main":false}}), Some("main"));
    assert_refusal(shell_verdict(&h, PermissionMode::Manual, "git push -u origin HEAD").await, "HEAD", "main");
    let h = shell_harness(json!({}), Some("u/W1/unit"));
    assert_refusal(shell_verdict(&h, PermissionMode::Manual, "git push -u origin HEAD").await, "HEAD", "unit");
    let h = shell_harness(json!({}), None);
    std::fs::write(h.root.join(".git/HEAD"), "0123456789abcdef0123456789abcdef01234567\n").unwrap();
    let v = shell_verdict(&h, PermissionMode::Manual, "git push origin HEAD").await;
    assert_not_denied(&v, PermissionMode::Manual, "detached HEAD");
}

#[tokio::test]
async fn a_short_tag_name_is_a_tag_push() {
    for tags in [false, true] {
        let h = shell_harness(json!({"push_kinds":{"tags":tags,"unit":!tags}}), Some("main"));
        std::fs::create_dir_all(h.root.join(".git/refs/tags")).unwrap();
        std::fs::write(h.root.join(".git/refs/tags/v1.2.0"), "0123456789abcdef0123456789abcdef01234567\n").unwrap();
        std::fs::write(h.root.join(".git/packed-refs"), "# pack-refs\n0123456789abcdef0123456789abcdef01234567 refs/tags/v0.9\n").unwrap();
        for tag in ["v1.2.0", "v0.9"] {
            let command = format!("git push origin {tag}");
            let v = shell_verdict(&h, PermissionMode::Manual, &command).await;
            if tags {
                assert_not_denied(&v, PermissionMode::Manual, &command);
            } else {
                assert_refusal(v, tag, "tags");
            }
        }
        let v = shell_verdict(&h, PermissionMode::Manual, "git push origin v2.0.0").await;
        if tags {
            assert_refusal(v, "v2.0.0", "unit");
        } else {
            assert_not_denied(&v, PermissionMode::Manual, "git push origin v2.0.0");
        }
    }
}

#[tokio::test]
async fn a_branch_deletion_is_left_to_the_destructive_class() {
    let h = shell_harness(json!({}), Some("main"));
    for command in ["git push origin --delete old", "git push -d origin old", "git push origin :old"] {
        let v = shell_verdict(&h, PermissionMode::Manual, command).await;
        assert!(!policy_common::is_deny(&v), "{command}: {v:?}");
    }
}

#[tokio::test]
async fn deny_applies_in_yolo_mode() {
    let h = shell_harness(json!({"enabled":false}), Some("u/W1/unit"));
    assert_refusal(shell_verdict(&h, PermissionMode::Yolo, "git push origin").await, "u/W1/unit", "unit");
    assert_refusal(shell_verdict(&h, PermissionMode::Yolo, "git push origin HEAD:integ/W1").await, "integ/W1", "integ");
}

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

struct PushScenario;

impl Pipeline for PushScenario {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            let task = TaskPlan { id: "T0".into(), title: "add search".into(), write_set: vec!["a.rs".into()], ..Default::default() };
            let plan = Plan { decisions: Vec::new(), understanding: "Add Search Support".into(), tasks: vec![task.clone()] };
            policy.plan_start(t, &plan).await.expect("plan_start");
            std::fs::write(t.shared().root.join("a.rs"), "changed\n").unwrap();
            let report = TaskReport { ok: true, summary: String::new(), changed: task.write_set.clone(), review: None, gate: None, deferred: Vec::new() };
            let routed = RoutedTask { task, role: Role::Worker, difficulty: 0.0, confidence: 1.0, attempt: 1, fix: None };
            policy.task_done(t, &plan, &routed, &report).await;
            policy.plan_done(t, &plan, &[report]).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn git_policy_push_skips_a_unit_branch_when_unit_push_is_off_and_pushes_when_on() {
    for enabled in [false, true] {
        let env = loop_common::Env::new();
        git(&env.root, &["init", "-b", "main"]);
        git(&env.root, &["config", "user.name", "Test"]);
        git(&env.root, &["config", "user.email", "test@example.invalid"]);
        std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
        git(&env.root, &["add", "initial.rs"]);
        git(&env.root, &["commit", "-m", "chore: initial"]);
        let remote = env.tmp.path().join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        git(&remote, &["init", "--bare"]);
        git(&env.root, &["remote", "add", "origin", remote.to_str().unwrap()]);
        kit::configure(&env.home(), false, "", Some(json!({"git":{
            "commit":"per_task","push":"auto","dirty_tree":"continue","protect":[],"push_kinds":{"unit":enabled}
        }})));
        let opened = kit::open(&env.home(), &env.root, ScriptedProvider::new(vec![kit::done("feat: add search")]),
            kit::standard(2, 0.9), vec![], Approvals::DenyAll, |b| { b.pipeline(Arc::new(PushScenario)); });
        let (mut front, handle) = (opened.front, opened.handle);
        let events = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop_common::started(&mut front).await;
            loop_common::run_turn(&mut front, "execute").await
        }).await.expect("push scenario timed out");
        loop_common::finish(front, handle).await;
        assert!(events.iter().any(|e| matches!(e, Event::Commit { .. })), "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
        let branch = "feat/add-search-support";
        assert_eq!(raw(&remote, &["rev-parse", "--verify", &format!("refs/heads/{branch}")]).status.success(), enabled);
        assert_eq!(events.iter().filter(|e| matches!(e, Event::Status { verb, target, .. }
            if verb == "push" && target == &format!("{branch} skipped: workflow.git.push_kinds.unit is false"))).count(), usize::from(!enabled));
    }
}
