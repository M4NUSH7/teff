//! The permission check judges the command that really runs: through `rtk`, shell wrappers and both command texts.

#[path = "suite/policy_common/mod.rs"]
mod policy_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::PathBuf;

use policy_common::{Harness, check, file, input, is_allow, is_ask, is_deny, mcp, req};
use serde_json::json;
use teff_core::hard_gate::{HardCx, refuse};
use teff_core::permission::{Permissions, Verdict};
use teff_core::plan_gate::read_only_command;
use teff_core::policy::{Class, PathCx, Policy, ShellKind, classify_command};
use teff_core::protocol::PermissionMode;
use teff_core::session::prepare_in;
use teff_core::tool::{Action, ActionKind, ToolProvider};
use teff_store::TeffHome;
use tools_common::{Env, session_agent, tool};

/// A shell action as the shell tool fills it: what the model wrote and what runs.
fn act(source: &str, run: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, format!("run {source}"));
    a.command = Some(run.into());
    a.source_command = Some(source.into());
    a
}

fn plain(cmd: &str) -> Action {
    act(cmd, cmd)
}

async fn verdict(h: &Harness, mode: PermissionMode, a: Action) -> Verdict {
    check(&h.policy, mode, &[a], "shell", &h.root, &input()).await
}

fn classes(h: &Harness, cmd: &str) -> Vec<Class> {
    let home = h.home();
    classify_command(cmd, ShellKind::Posix, &PathCx { root: &h.root, home: &home })
}

fn same_kind(a: &Verdict, b: &Verdict) -> bool {
    std::mem::discriminant(a) == std::mem::discriminant(b)
}

/// The wrapped command gets the verdict and the classes of the bare one, and is not allowed.
async fn assert_as_bare(h: &Harness, bare: &str, wrapped: &str) {
    let (vb, vw) = (verdict(h, PermissionMode::Auto, plain(bare)).await, verdict(h, PermissionMode::Auto, plain(wrapped)).await);
    assert!(!is_allow(&vb), "`{bare}` is allowed: {vb:?}");
    assert!(!is_allow(&vw) && same_kind(&vb, &vw), "`{wrapped}` got {vw:?}, `{bare}` got {vb:?}");
    assert_eq!(classes(h, bare), classes(h, wrapped), "classes of `{wrapped}`");
}

/// A harness whose project says `git` in `workflow.json` and is on `branch`.
fn git_harness(git: serde_json::Value, branch: &str) -> Harness {
    let mut h = Harness::new();
    std::fs::write(h.root.join(".teff/workflow.json"), json!({"git": git}).to_string()).unwrap();
    std::fs::write(h.root.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    let prepared = prepare_in(TeffHome::at(h.home()), &h.root).unwrap();
    h.policy = Policy::from_prepared(&prepared);
    h.policy.set_lists(&[], &[], &[]);
    h
}

fn ask_reason(v: &Verdict) -> &str {
    match v {
        Verdict::Ask { reason } => reason,
        other => panic!("expected a question, got {other:?}"),
    }
}

const CLASS_NAMES: [&str; 11] = [
    "ReadIn", "ReadOut", "WriteIn", "WriteOut", "ShellSafe", "DeleteIn", "DeleteOut", "GitDestructive", "External", "Mcp", "Unknown",
];

#[tokio::test]
async fn git_through_rtk_asks() {
    let h = Harness::new();
    for bare in ["git push origin main", "git branch -D x", "git push origin --delete x", "git reset --hard", "git clean -fdx"] {
        assert_as_bare(&h, bare, &format!("rtk {bare}")).await;
        assert!(!is_allow(&verdict(&h, PermissionMode::Auto, act(bare, &format!("rtk {bare}"))).await), "rewritten `{bare}`");
    }
}

#[tokio::test]
async fn gh_and_curl_through_rtk_ask() {
    let h = Harness::new();
    for bare in ["gh pr create", "gh release delete v1", "curl -X POST https://example.com"] {
        assert_as_bare(&h, bare, &format!("rtk {bare}")).await;
        assert!(classes(&h, &format!("rtk {bare}")).contains(&Class::External), "`rtk {bare}`");
    }
}

#[tokio::test]
async fn proxy_and_bypass_are_opened() {
    let h = Harness::new();
    for wrapper in ["rtk proxy", "rtk bypass", "rtk err", "rtk test", "rtk summary", "rtk run -c"] {
        let cmd = format!("{wrapper} git push origin main");
        assert!(classes(&h, &cmd).contains(&Class::External), "classes of `{cmd}`");
        assert_as_bare(&h, "git push origin main", &cmd).await;
    }
}

#[tokio::test]
async fn shell_wrappers_are_opened() {
    let h = Harness::new();
    for wrapper in ["sh -c", "bash -lc", "pwsh -Command", "cmd /c"] {
        let cmd = format!("{wrapper} \"git push origin main\"");
        assert!(classes(&h, &cmd).contains(&Class::External), "classes of `{cmd}`");
        assert!(!is_allow(&verdict(&h, PermissionMode::Auto, plain(&cmd)).await), "`{cmd}` is allowed");
    }
    for nested in ["sh -c \"bash -c 'git push origin main'\"", "rtk sh -c \"bash -lc 'git push origin main'\""] {
        assert!(classes(&h, nested).contains(&Class::External), "classes of `{nested}`");
    }
}

#[tokio::test]
async fn a_chain_takes_the_strictest() {
    let h = Harness::new();
    assert_as_bare(&h, "ls && git push -f; echo ok", "rtk ls && rtk git push -f; echo ok").await;
    assert!(classes(&h, "rtk ls && rtk git push -f; echo ok").contains(&Class::GitDestructive));
    assert!(classes(&h, "rtk ls && rtk git push origin main; echo ok").contains(&Class::External));
    let v = verdict(&h, PermissionMode::Auto, plain("rtk ls && rtk git push origin main; echo ok")).await;
    assert!(!is_allow(&v), "{v:?}");
}

#[tokio::test]
async fn too_deep_or_unreadable_asks() {
    let h = Harness::new();
    for cmd in ["rtk proxy rtk proxy rtk proxy rtk proxy rtk proxy ls", "sh -c \"$X\"", "sh -c \"echo 'oops\""] {
        assert!(classes(&h, cmd).contains(&Class::Unknown), "classes of `{cmd}`");
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_ask(&v), "`{cmd}` got {v:?}");
    }
}

#[tokio::test]
async fn both_commands_are_judged() {
    let h = Harness::new();
    let push = "git push origin main";
    for (source, run) in [("ls", push), (push, "ls")] {
        let a = act(source, run);
        assert!(h.policy.classify(&a).contains(&Class::External), "classes of source `{source}` run `{run}`");
        let v = verdict(&h, PermissionMode::Auto, a).await;
        assert!(is_ask(&v), "source `{source}` run `{run}` got {v:?}");
    }
}

#[tokio::test]
async fn deny_rules_see_through() {
    let mut h = Harness::new();
    h.policy.set_lists(&["shell(git push --force*)"], &[], &[]);
    for cmd in ["git push --force", "rtk git push --force", "rtk proxy git push --force origin main", "sh -c \"git push --force\""] {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_deny(&v), "`{cmd}` got {v:?}");
    }
    let v = verdict(&h, PermissionMode::Auto, act("git push --force", "rtk git status")).await;
    assert!(is_deny(&v), "the model's text is a segment too: {v:?}");
    let v = verdict(&h, PermissionMode::Auto, plain("rtk git status")).await;
    assert!(!is_deny(&v), "{v:?}");
}

#[tokio::test]
async fn allow_rules_need_every_segment() {
    let mut h = Harness::new();
    h.policy.set_lists(&[], &[], &["shell(git status*)"]);
    for cmd in ["git status", "rtk git status", "rtk proxy git status -s"] {
        let v = verdict(&h, PermissionMode::Manual, plain(cmd)).await;
        assert!(is_allow(&v), "`{cmd}` got {v:?}");
    }
    for cmd in ["rtk git status && rtk git push origin main", "rtk git status; rtk git stash drop", "git status && git stash drop"] {
        let v = verdict(&h, PermissionMode::Manual, plain(cmd)).await;
        assert!(!is_allow(&v), "`{cmd}` got {v:?}");
    }
    let v = verdict(&h, PermissionMode::Manual, act("git status", "rtk git stash drop")).await;
    assert!(!is_allow(&v), "the run command counts too: {v:?}");
}

#[tokio::test]
async fn protected_paths_see_through() {
    let h = Harness::new();
    for cmd in [
        "rm .git/config",
        "rtk rm .git/config",
        "sh -c \"echo x > .git/config\"",
        "rtk proxy sh -c \"echo x > .teff/permissions.toml\"",
    ] {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_deny(&v), "`{cmd}` got {v:?}");
    }
}

#[tokio::test]
async fn always_is_never_wider() {
    let h = Harness::new();
    let inp = input();
    let remembered = [plain("git status")];
    h.policy.remember(&req(PermissionMode::Manual, &remembered, None, "shell", &h.root, &inp));
    for cmd in ["git status", "rtk git status"] {
        let v = verdict(&h, PermissionMode::Manual, plain(cmd)).await;
        assert!(is_allow(&v), "`{cmd}` got {v:?}");
    }
    for cmd in ["rtk git stash drop", "rtk git status && rtk git push origin main", "git stash drop", "rtk git status -s"] {
        let v = verdict(&h, PermissionMode::Manual, plain(cmd)).await;
        assert!(!is_allow(&v), "`{cmd}` got {v:?}");
    }
}

#[tokio::test]
async fn plan_gate_and_push_check_see_through() {
    let h = git_harness(json!({"enabled": false, "push_kinds": {"unit": false}}), "u/W1/unit");
    for cmd in ["git push", "rtk git push", "sh -c \"git push\""] {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_deny(&v), "push check: `{cmd}` got {v:?}");
    }
    let h = git_harness(json!({"protect_default": true}), "main");
    for cmd in ["git commit -m x", "rtk git commit -m x", "sh -c \"git commit -m x\""] {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_deny(&v), "commit check: `{cmd}` got {v:?}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let (root, teff_home, user_home) = (tmp.path().join("proj"), tmp.path().join("teff-home"), tmp.path().join("home"));
    for dir in [root.join(".teff"), teff_home.clone(), user_home.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let cx = HardCx { root: &root, teff_home: &teff_home, user_home: Some(&user_home), extra_roots: &[] };
    for cmd in ["rm -rf /", "rtk rm -rf /", "rtk proxy sudo ls", "sh -c \"sudo ls\""] {
        assert!(refuse(&plain(cmd), ShellKind::Posix, &cx).is_some(), "hard gate: `{cmd}` is not refused");
    }

    let (home, checks) = (user_home.as_path(), Vec::<String>::new());
    for cmd in ["rtk git commit -m x", "rtk git push", "rtk proxy git push", "sh -c \"git push\""] {
        assert!(!read_only_command(cmd, ShellKind::Posix, &root, home, &checks), "plan check: `{cmd}` is read-only");
    }
    assert!(read_only_command("rtk git status", ShellKind::Posix, &root, home, &checks));
}

#[cfg_attr(windows, allow(unused_variables))]
fn fake_rtk(env: &Env) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tools");
    if cfg!(windows) {
        return dir.join("rtk.cmd");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let copy = env.tmp.path().join("rtk");
        std::fs::copy(dir.join("rtk.sh"), &copy).unwrap();
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..100 {
            match std::process::Command::new(&copy).arg("--version").output() {
                Err(e) if e.raw_os_error() == Some(26) => std::thread::sleep(std::time::Duration::from_millis(20)),
                _ => break,
            }
        }
        return copy;
    }
    #[allow(unreachable_code)]
    dir.join("rtk.sh")
}

#[tokio::test]
async fn the_question_names_the_real_command() {
    let env = Env::new();
    let shell = tool(&env.provider(fake_rtk(&env), &[]).tools(&session_agent()), "shell");
    let a = shell.actions(&json!({"command": "rtk-3"}), &env.cx("c1")).unwrap().remove(0);
    assert_eq!(a.command.as_deref(), Some("echo REWRITTEN-3"));
    assert_eq!(a.source_command.as_deref(), Some("rtk-3"));
    assert_eq!(a.display, "run rtk-3");

    let h = Harness::new();
    let v = verdict(&h, PermissionMode::Auto, plain("git push origin main")).await;
    assert_eq!(ask_reason(&v), "sends commits to the server");
    let v = verdict(&h, PermissionMode::Auto, act("sh -c \"git push origin main\"", "sh -c \"git push origin main\"")).await;
    let reason = ask_reason(&v);
    assert!(reason.starts_with("sends commits to the server") && reason.ends_with(": git push origin main"), "{reason}");
    let v = verdict(&h, PermissionMode::Auto, act("rtk-3", "rtk git push origin main")).await;
    assert!(!ask_reason(&v).contains("REWRITTEN") && !CLASS_NAMES.iter().any(|n| ask_reason(&v).contains(n)), "{v:?}");
}

#[tokio::test]
async fn every_class_has_a_plain_reason() {
    let h = Harness::new();
    let inp = input();
    let outside = h.outside.join("sib.txt");
    let exact = [
        (PermissionMode::Auto, "git push origin main", "sends commits to the server"),
        (PermissionMode::Auto, "git branch -D x", "deletes a branch"),
        (PermissionMode::Auto, "curl -X POST https://example.com", "reaches the network"),
        (PermissionMode::Auto, "rm inside.txt", "deletes files"),
        (PermissionMode::Auto, "eval x", "teff does not know this command"),
    ];
    let mut all: Vec<(String, Verdict)> = Vec::new();
    for (mode, cmd, want) in exact {
        let v = verdict(&h, mode, plain(cmd)).await;
        assert_eq!(ask_reason(&v), want, "`{cmd}`");
        all.push((cmd.into(), v));
    }
    let others = [
        ("write inside", PermissionMode::Manual, file(ActionKind::Write, h.inside()), "write"),
        ("write outside", PermissionMode::Auto, file(ActionKind::Write, outside.clone()), "write"),
        ("read outside", PermissionMode::Auto, file(ActionKind::Read, outside.clone()), "read"),
        ("delete outside", PermissionMode::Auto, file(ActionKind::Delete, outside), "write"),
        ("mcp", PermissionMode::Manual, mcp("docs", "x"), "mcp"),
    ];
    for (name, mode, action, tool) in others {
        all.push((name.into(), check(&h.policy, mode, &[action], tool, &h.root, &inp).await));
    }
    assert_eq!(ask_reason(&all[5].1), "writes in this project");
    assert_eq!(ask_reason(&all[6].1), "writes outside this project");
    for (name, v) in &all {
        let reason = ask_reason(v);
        assert!(!reason.is_empty() && reason.chars().count() <= 45, "{name}: {reason:?}");
        assert!(!CLASS_NAMES.iter().any(|n| reason.contains(n)), "{name}: {reason:?}");
        for word in reason.split_whitespace() {
            assert!(!word.chars().skip(1).any(char::is_uppercase), "{name}: {reason:?}");
        }
    }
}

#[tokio::test]
async fn rtk_own_commands() {
    let h = Harness::new();
    for cmd in ["rtk gain", "rtk --version", "rtk --help", "rtk discover"] {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_allow(&v), "`{cmd}` got {v:?}");
    }
    for cmd in ["rtk init", "rtk config", "rtk telemetry", "rtk hook", "rtk trust", "rtk untrust", "rtk learn", "rtk frobnicate"] {
        assert!(classes(&h, cmd).contains(&Class::Unknown), "classes of `{cmd}`");
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        assert!(is_ask(&v), "`{cmd}` got {v:?}");
    }
}

#[tokio::test]
async fn harmless_commands_still_run() {
    let h = Harness::new();
    let table = [
        "ls",
        "ls -la src",
        "rtk ls",
        "rtk cargo test",
        "rtk git status",
        "git status",
        "git diff",
        "rtk git diff --stat",
        "git log --oneline -n 5",
        "rtk git log -n 3",
        "git rev-parse HEAD",
        "rtk read inside.txt",
        "cat inside.txt",
        "cargo check -p teff-core",
        "cargo fmt --check",
        "rtk cargo clippy --all-targets",
        "rg needle src",
        "rtk grep needle src",
        "echo ok",
        "pwd",
        "wc -l inside.txt",
        "rtk wc inside.txt",
        "sh -c \"ls\"",
        "rtk gain",
    ];
    assert_eq!(table.len(), 24);
    let mut asked = Vec::new();
    for cmd in table {
        let v = verdict(&h, PermissionMode::Auto, plain(cmd)).await;
        if !is_allow(&v) {
            asked.push(format!("{cmd}: {v:?}"));
        }
    }
    assert!(asked.is_empty(), "commands that ask: {asked:#?}");
}
