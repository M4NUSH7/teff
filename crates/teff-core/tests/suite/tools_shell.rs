//! `shell`: the argument vector, working directory, exit codes, timeout, interrupt, RTK, the
//! cut and the facts it records.

use crate::tools_common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Method, ToolProvider};
use tools_common::*;

/// A shell command that works in PowerShell and in `sh`.
fn pick(windows: &str, unix: &str) -> String {
    if cfg!(windows) { windows } else { unix }.to_string()
}

/// The fake `rtk` fixture for this platform, runnable.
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
        // a just-copied executable can be busy (ETXTBSY) while a parallel test forks; wait until it spawns (R21, W27)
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

fn shell(env: &Env) -> std::sync::Arc<dyn teff_core::tool::Tool> {
    tool(&session_tools(env), "shell")
}

#[tokio::test]
async fn tools_shell_runs_a_command_and_reports_the_exit() {
    let env = Env::new();
    let out = run(&shell(&env), json!({"command": "echo hello"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.content, "exit 0\nhello");
    assert_eq!(out.exit_code, Some(0));
    assert_eq!(out.error, None);
    assert!(out.compression.is_none());
}

#[tokio::test]
async fn tools_shell_nonzero_exit_names_the_error_line() {
    let env = Env::new();
    let sh = shell(&env);
    let out = run(&sh, json!({"command": "echo compiling; echo 'boom: fatal problem'; echo tail; exit 3"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert_eq!(out.exit_code, Some(3));
    assert!(out.content.starts_with("exit 3\n"), "{}", out.content);
    assert_eq!(out.error.as_deref(), Some("boom: fatal problem"));

    // No error word: the last non-empty line.
    let out = run(&sh, json!({"command": "echo one; echo two; exit 1"}), &env.cx("c2")).await;
    assert_eq!(out.error.as_deref(), Some("two"));
}

#[tokio::test]
async fn tools_shell_merges_stdout_and_stderr() {
    let env = Env::new();
    let cmd = pick(
        "[Console]::Error.WriteLine('to-stderr'); Write-Output 'to-stdout'",
        "echo to-stderr 1>&2; echo to-stdout",
    );
    let out = run(&shell(&env), json!({"command": cmd}), &env.cx("c1")).await;
    assert!(out.content.contains("to-stderr"), "{}", out.content);
    assert!(out.content.contains("to-stdout"), "{}", out.content);
}

#[tokio::test]
async fn tools_shell_runs_in_cwd_inside_the_project_only() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("sub/dir")).unwrap();
    let sh = shell(&env);
    let pwd = pick("(Get-Location).Path", "pwd");

    let root = run(&sh, json!({"command": pwd}), &env.cx("c1")).await;
    assert!(root.content.trim_end().ends_with("proj"), "{}", root.content);
    let sub = run(&sh, json!({"command": pwd, "cwd": "sub/dir"}), &env.cx("c2")).await;
    assert!(sub.content.trim_end().ends_with("dir"), "{}", sub.content);
    let abs = run(&sh, json!({"command": pwd, "cwd": env.root.join("sub").to_string_lossy()}), &env.cx("c3")).await;
    assert!(abs.content.trim_end().ends_with("sub"), "{}", abs.content);

    let a = sh.actions(&json!({"command": "ls", "cwd": "sub"}), &env.cx("c4")).unwrap();
    assert_eq!(a[0].paths, [env.root.join("sub")]);
    for bad in ["..", "../elsewhere", "sub/../..", &env.tmp.path().to_string_lossy()] {
        let err = sh.actions(&json!({"command": "ls", "cwd": bad}), &env.cx("c5")).map_err(invalid).unwrap_err();
        assert!(err.contains("inside the project"), "{bad}: {err}");
    }
    let missing = run(&sh, json!({"command": "ls", "cwd": "nope"}), &env.cx("c6")).await;
    assert_eq!(missing.status, ToolStatus::Failed);
}

#[tokio::test]
async fn tools_shell_has_no_stdin() {
    let env = Env::new();
    let cmd = pick("$x = [Console]::In.ReadLine(); if ($null -eq $x) { 'eof' } else { 'got input' }", "if read x; then echo 'got input'; else echo eof; fi");
    let started = Instant::now();
    let out = run(&shell(&env), json!({"command": cmd}), &env.cx("c1")).await;
    assert!(out.content.contains("eof"), "{}", out.content);
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn tools_shell_timeout_kills_the_tree_and_keeps_partial_output() {
    let env = Env::new();
    let cmd = pick("Write-Output 'before'; Start-Sleep -Seconds 60", "echo before; sleep 60");
    let started = Instant::now();
    let out = run(&shell(&env), json!({"command": cmd, "timeout_ms": 12000}), &env.cx("c1")).await;
    assert!(started.elapsed() < Duration::from_secs(90), "{:?}", started.elapsed());
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.starts_with("timed out after 12 s"), "{}", out.content);
    assert!(out.content.contains("before"), "{}", out.content);
    assert_eq!(out.exit_code, None);
    assert_eq!(out.error.as_deref(), Some("timed out after 12 s"));
}

#[tokio::test]
async fn tools_shell_interrupt_cancels_and_kills() {
    let env = Env::new();
    // The command says when it is running; the interrupt waits for that, however slow the
    // shell is to start.
    let marker = env.tmp.path().join("running");
    let m = marker.to_string_lossy().into_owned();
    let cmd = pick(
        &format!("Write-Output 'started'; Set-Content -Path '{m}' -Value x; Start-Sleep -Seconds 60"),
        &format!("echo started; echo x > '{m}'; sleep 60"),
    );
    let sh = shell(&env);
    let cx = env.cx("c1");
    let cancel = env.cancel.clone();
    let stopper = tokio::spawn(async move {
        let waited = Instant::now();
        while !marker.exists() && waited.elapsed() < Duration::from_secs(60) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.send_replace(true);
    });
    let started = Instant::now();
    let out = run(&sh, json!({"command": cmd}), &cx).await;
    stopper.await.unwrap();
    env.cancel.send_replace(false);
    assert!(started.elapsed() < Duration::from_secs(90), "{:?}", started.elapsed());
    assert_eq!(out.status, ToolStatus::Cancelled);
    assert!(out.content.starts_with("cancelled"), "{}", out.content);
    assert!(out.content.contains("started"), "{}", out.content);
}

#[test]
fn tools_shell_action_is_one_shell_with_the_command_and_cwd() {
    let env = Env::new();
    let a = shell(&env).actions(&json!({"command": "git status"}), &env.cx("c1")).unwrap();
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].kind, teff_core::tool::ActionKind::Shell);
    assert_eq!(a[0].command.as_deref(), Some("git status"));
    assert_eq!(a[0].paths, std::slice::from_ref(&env.root));
    assert_eq!(a[0].ask, None);
    for bad in [json!({}), json!({"command": "  "}), json!({"command": "x", "timeout_ms": 0}), json!({"command": 5})] {
        assert!(shell(&env).actions(&bad, &env.cx("c2")).is_err(), "{bad}");
    }
}

// ---------------------------------------------------------------------------------------
// RTK

fn rtk_shell(env: &Env) -> std::sync::Arc<dyn teff_core::tool::Tool> {
    let rtk = fake_rtk(env);
    tool(&env.provider(rtk, &[]).tools(&session_agent()), "shell")
}

#[tokio::test]
async fn tools_rtk_exit_0_runs_the_rewritten_command() {
    let env = Env::new();
    let sh = rtk_shell(&env);
    let cx = env.cx("c1");
    let a = sh.actions(&json!({"command": "rtk-0"}), &cx).unwrap();
    assert_eq!(a[0].command.as_deref(), Some("echo REWRITTEN-0"));
    assert_eq!(a[0].ask, None);

    // The command that runs is exactly `Action::command`: the original would fail.
    let out = sh.call(json!({"command": "rtk-0"}), &cx).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.content, "exit 0\nREWRITTEN-0");
    // RTK-only rewrites claim no saving.
    let c = out.compression.expect("a rewrite is recorded");
    assert_eq!(c.method, Method::Rewritten);
    assert_eq!(c.bytes_before, c.bytes_after);
    assert_eq!(c.bytes_after as usize, out.content.len());
    assert_eq!(c.blob, None);
}

#[tokio::test]
async fn tools_rtk_exit_1_and_2_keep_the_original() {
    let env = Env::new();
    let sh = rtk_shell(&env);
    for cmd in ["rtk-1", "rtk-2"] {
        let a = sh.actions(&json!({"command": cmd}), &env.cx("c1")).unwrap();
        assert_eq!(a[0].command.as_deref(), Some(cmd));
        assert_eq!(a[0].ask, None);
    }
}

#[tokio::test]
async fn exit_three_rewrites_without_asking() {
    let env = Env::new();
    let sh = rtk_shell(&env);
    let cx = env.cx("c1");
    let a = sh.actions(&json!({"command": "rtk-3"}), &cx).unwrap();
    assert_eq!(a[0].command.as_deref(), Some("echo REWRITTEN-3"));
    assert_eq!(a[0].ask, None);
    let out = sh.call(json!({"command": "rtk-3"}), &cx).await;
    assert_eq!(out.content, "exit 0\nREWRITTEN-3");
}

#[tokio::test]
async fn tools_rtk_garbage_or_a_missing_binary_falls_back_and_logs_once() {
    let env = Env::new();
    let sh = rtk_shell(&env);
    for (i, cmd) in ["rtk-garbage", "rtk-empty", "rtk-unknown"].iter().enumerate() {
        let a = sh.actions(&json!({"command": cmd}), &env.cx(&format!("g{i}"))).unwrap();
        assert_eq!(a[0].command.as_deref(), Some(*cmd), "{cmd}");
        assert_eq!(a[0].ask, None);
    }
    assert_eq!(rtk_errors(&env).await, 1, "logged once per session");

    let missing = tool(&session_tools(&env), "shell");
    for i in 0..3 {
        let a = missing.actions(&json!({"command": "echo hi"}), &env.cx(&format!("m{i}"))).unwrap();
        assert_eq!(a[0].command.as_deref(), Some("echo hi"));
    }
    assert_eq!(rtk_errors(&env).await, 2, "one more for the other session's tools");
}

async fn rtk_errors(env: &Env) -> i64 {
    // Store writes are queued; give the writer a moment.
    for _ in 0..40 {
        let n = env
            .db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM errors WHERE code = 'rtk'", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        if n > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            return env
                .db
                .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM errors WHERE code = 'rtk'", [], |r| r.get::<_, i64>(0))?))
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    0
}

// ---------------------------------------------------------------------------------------
// The cut

fn many_lines(n: usize, marker_at: usize) -> String {
    pick(
        &format!("1..{n} | ForEach-Object {{ if ($_ -eq {marker_at}) {{ 'fatal: boom in the middle' }} else {{ \"line $_\" }} }}"),
        &format!("seq 1 {n} | awk '{{ if ($1 == {marker_at}) print \"fatal: boom in the middle\"; else print \"line \" $1 }}'"),
    )
}

#[tokio::test]
async fn tools_shell_long_output_is_cut_and_saved_as_a_blob() {
    let env = Env::new();
    let sh = shell(&env);
    let out = run(&sh, json!({"command": many_lines(3000, 1500)}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let c = out.compression.clone().expect("a cut is recorded");
    assert_eq!(c.method, Method::Truncated);
    let sha = c.blob.clone().expect("the full output is kept");
    assert_eq!(sha.len(), 64);

    assert!(out.content.starts_with("exit 0\nline 1\nline 2\n"), "{}", out.content);
    assert!(out.content.contains("fatal: boom in the middle"));
    assert!(out.content.contains("lines omitted …"));
    assert!(out.content.contains("line 3000"));
    assert!(out.content.ends_with(&format!("[full output: blob {sha}]")));
    assert!(out.content.chars().count() < 4000 + 100, "{}", out.content.chars().count());

    // Real byte counts: the whole original, and what the model sees.
    let full = teff_store::blobs::get(&env.folder, &sha).unwrap();
    assert!(String::from_utf8(full.clone()).unwrap().lines().count() == 3000);
    assert_eq!(c.bytes_before as usize, "exit 0\n".len() + full.len());
    assert_eq!(c.bytes_after as usize, out.content.len());

    // The model asks for the middle and gets it.
    let read = tool(&session_tools(&env), "read");
    let mid = run(&read, json!({"blob": sha, "start_line": 1499, "end_line": 1501}), &env.cx("c2")).await;
    assert_eq!(mid.content, "1499\tline 1499\n1500\tfatal: boom in the middle\n1501\tline 1501");
}

#[tokio::test]
async fn tools_shell_output_at_the_limit_is_untouched() {
    let env = Env::new();
    // Default limit 4000; 200 lines of "line N" is about 1.4k.
    let out = run(&shell(&env), json!({"command": many_lines(200, 100)}), &env.cx("c1")).await;
    assert!(out.compression.is_none());
    assert!(out.content.contains("line 200") && out.content.contains("line 1\n"));
}

#[tokio::test]
async fn tools_shell_keeps_the_original_when_the_cut_is_not_half() {
    let env = Env::new();
    // About 4,300 characters of output: the cut candidate cannot be at most half of it.
    let out = run(&shell(&env), json!({"command": many_lines(550, 300)}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert!(out.compression.is_none(), "{:?}", out.compression);
    assert!(out.content.contains("line 550"));
    assert!(!out.content.contains("[full output"));
    assert!(out.content.chars().count() > 4000);
}
