//! Review fixes of 52-W1: no flag and no shell wrapper hides a push or a delete of the home folder; a wrong branch name is not an empty repository.

#[path = "suite/policy_common/mod.rs"]
mod policy_common;

use std::path::Path;
use std::process::Command;

use policy_common::{Harness, check, input, is_allow};
use teff_core::git::{Git, GitError};
use teff_core::hard_gate::{HardCx, refuse};
use teff_core::permission::Verdict;
use teff_core::policy::{Class, PathCx, ShellKind, classify_command};
use teff_core::protocol::PermissionMode;
use teff_core::tool::{Action, ActionKind};

fn plain(cmd: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, format!("run {cmd}"));
    a.command = Some(cmd.into());
    a.source_command = Some(cmd.into());
    a
}

async fn verdict(h: &Harness, cmd: &str) -> Verdict {
    check(&h.policy, PermissionMode::Auto, &[plain(cmd)], "shell", &h.root, &input()).await
}

fn classes(h: &Harness, cmd: &str) -> Vec<Class> {
    let home = h.home();
    classify_command(cmd, ShellKind::Posix, &PathCx { root: &h.root, home: &home })
}

/// `wrapped` is judged like `bare`: the same classes, and not allowed.
async fn assert_as_bare(h: &Harness, bare: &str, wrapped: &str) {
    let (vb, vw) = (verdict(h, bare).await, verdict(h, wrapped).await);
    assert!(!is_allow(&vb), "`{bare}` is allowed: {vb:?}");
    assert!(!is_allow(&vw), "`{wrapped}` is allowed: {vw:?}");
    assert_eq!(classes(h, bare), classes(h, wrapped), "classes of `{wrapped}`");
}

/// A project, a teff home and a user home in a temp folder; `f` gets the hard gate's view of them.
fn with_cx<R>(f: impl FnOnce(&HardCx<'_>) -> R) -> R {
    let tmp = tempfile::tempdir().unwrap();
    let (root, teff_home, user_home) = (tmp.path().join("proj"), tmp.path().join("teff-home"), tmp.path().join("home"));
    for dir in [root.join(".teff"), teff_home.clone(), user_home.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    f(&HardCx { root: &root, teff_home: &teff_home, user_home: Some(&user_home), extra_roots: &[] })
}

fn refused(cmd: &str, cx: &HardCx<'_>) -> bool {
    refuse(&plain(cmd), ShellKind::Posix, cx).is_some()
}

#[tokio::test]
async fn shell_option_words_do_not_hide_the_command() {
    let h = Harness::new();
    let wrapped = [
        "bash -c -- 'git push origin main'",
        "bash -c -e 'git push origin main'",
        "bash -c -o pipefail 'git push origin main'",
        "sh -c +O extglob 'git push origin main'",
        "zsh -c -eo pipefail 'git push origin main'",
    ];
    for cmd in wrapped {
        assert!(classes(&h, cmd).contains(&Class::External), "classes of `{cmd}`");
        assert_as_bare(&h, "sh -c 'git push origin main'", cmd).await;
    }
    with_cx(|cx| {
        for cmd in ["bash -c -- 'rm -rf /'", "bash -c -e 'rm -rf /'", "bash -c -o pipefail 'rm -rf /'", "dash -c -- 'sudo ls'"] {
            assert!(refused(cmd, cx), "hard gate: `{cmd}` is not refused");
        }
    });
}

#[tokio::test]
async fn an_unknown_rtk_flag_does_not_hide_the_command() {
    let h = Harness::new();
    for flag in ["--skip-env", "--no-color", "-x"] {
        for cmd in [
            format!("rtk {flag} git push origin main"),
            format!("rtk {flag} proxy git push origin main"),
            format!("rtk {flag} sh -c 'git push origin main'"),
            format!("rtk {flag} read notes.txt"),
        ] {
            let v = verdict(&h, &cmd).await;
            assert!(!is_allow(&v), "`{cmd}` is allowed: {v:?}");
        }
        assert!(classes(&h, &format!("rtk {flag} git push origin main")).contains(&Class::External), "classes with {flag}");
    }
    with_cx(|cx| {
        for cmd in [
            "rtk --skip-env rm -rf /",
            "rtk --skip-env proxy rm -rf /",
            "rtk --skip-env sh -c 'rm -rf /'",
            "rtk -x -u rm -rf /",
        ] {
            assert!(refused(cmd, cx), "hard gate: `{cmd}` is not refused");
        }
        assert!(refused("rtk --skip-env sudo ls", cx));
    });
}

#[tokio::test]
async fn a_wrapper_with_a_variable_is_checked_by_its_text() {
    with_cx(|cx| {
        for cmd in [
            "sh -c \"rm -rf $HOME\"",
            "rtk sh -c \"rm -rf $HOME\"",
            "powershell -Command \"Remove-Item -Recurse $HOME\"",
            "cmd /c \"rd /s /q %USERPROFILE%\"",
            "sh -c \"bash -c 'rm -rf $HOME'\"",
        ] {
            assert!(refused(cmd, cx), "hard gate: `{cmd}` is not refused");
        }
        for cmd in ["sh -c \"echo $HOME\"", "sh -c \"rm -rf $BUILD_DIR/tmp\"", "rtk sh -c \"echo $HOME\""] {
            assert!(!refused(cmd, cx), "hard gate: `{cmd}` is refused");
        }
    });
    let h = Harness::new();
    let v = verdict(&h, "sh -c \"rm -rf $BUILD_DIR/tmp\"").await;
    assert!(!is_allow(&v), "the policy still asks: {v:?}");
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn open(root: &Path) -> Git {
    let project = teff_store::project::discover(root).unwrap();
    Git::open(root, &project).expect("a git project")
}

fn failed(result: Result<String, GitError>) -> String {
    match result {
        Err(GitError::Failed(text)) => text,
        other => panic!("expected a failure of git, got {other:?}"),
    }
}

#[tokio::test]
async fn a_wrong_branch_name_is_not_an_empty_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Test"]);
    git(&root, &["config", "user.email", "test@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    git(&root, &["config", "core.autocrlf", "false"]);

    let empty = failed(open(&root).diff_since("HEAD").await);
    assert!(empty.contains("no commit yet"), "an empty repository says so: {empty}");

    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "chore: base"]);

    let wrong = failed(open(&root).diff_since("no-such-branch").await);
    assert!(wrong.contains("no-such-branch"), "git's own line names the branch: {wrong}");
    assert!(!wrong.contains("no commit yet"), "a wrong name is not an empty repository: {wrong}");
}

#[tokio::test]
async fn a_c_and_an_o_in_one_word_do_not_hide_the_command() {
    let h = Harness::new();
    for cmd in [
        "bash -co pipefail 'git push origin main'",
        "bash -oc pipefail 'git push origin main'",
        "bash -c -oe pipefail 'git push origin main'",
    ] {
        assert!(classes(&h, cmd).contains(&Class::External), "classes of `{cmd}`");
        assert_as_bare(&h, "sh -c 'git push origin main'", cmd).await;
    }
}
