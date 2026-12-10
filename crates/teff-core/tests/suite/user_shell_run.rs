//! `!` through the engine: the transcript block, the cut and blob, the timeout, the refusal-only policy filter.

use crate::loop_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use loop_common::*;
use teff_core::commands::Registry;
use teff_core::permission::{Approval, PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{Event, FrontEnd, Op, PermissionMode, Role, TextKind};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_core::user_shell::run;
use tokio::sync::Mutex;

/// A shell line that prints `n` numbered lines in both shells.
fn lines_cmd(n: usize) -> String {
    if cfg!(windows) {
        format!("1..{n} | ForEach-Object {{ \"line $_ padded out text\" }}")
    } else {
        format!("i=0; while [ $i -lt {n} ]; do echo \"line $i padded out text\"; i=$((i+1)); done")
    }
}

/// Writes the home config.
fn config(env: &Env, text: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), text).unwrap();
}

/// Sends `/shell args` and returns the events up to its transcript block or error.
async fn shell(front: &mut FrontEnd, args: &str) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand {
            name: "shell".into(),
            args: args.into(),
        })
        .await
        .unwrap();
    until(front, |e| matches!(e, Event::Text { done: true, .. } | Event::Error { .. })).await
}

fn last_text(events: &[Event]) -> String {
    match events.last() {
        Some(Event::Text { kind: TextKind::Shell, text, .. }) => text.clone(),
        other => panic!("expected a text block, got {other:?}"),
    }
}

fn plain(env: &Env) -> (FrontEnd, teff_core::session::SessionHandle) {
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {})
}

#[tokio::test]
async fn the_block_shows_the_command_the_exit_and_both_streams() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle) = plain(&env);
    started(&mut front).await;

    let text = last_text(&shell(&mut front, "echo one; echo two").await);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("! echo one; echo two"), "{text}");
    assert_eq!(lines.next(), Some("exit 0"), "{text}");
    assert!(text.contains("one") && text.contains("two"), "{text}");

    let text = last_text(&shell(&mut front, "exit 1").await);
    assert!(text.contains("exit 1"), "{text}");

    let text = last_text(&shell(&mut front, "echo outline; echo errline 1>&2").await);
    assert!(text.contains("outline") && text.contains("errline"), "stderr is merged: {text}");

    // The line runs in the project root.
    shell(&mut front, "echo made > made.txt").await;
    assert!(env.root.join("made.txt").is_file());
    finish(front, handle).await;
}

#[tokio::test]
async fn output_over_the_limit_is_cut_and_the_blob_holds_all_of_it() {
    let env = Env::new();
    config(&env, "[context]\nshell_output_max = 300\n");
    let (mut front, handle) = plain(&env);
    started(&mut front).await;

    let text = last_text(&shell(&mut front, &lines_cmd(200)).await);
    let footer = text.lines().last().unwrap();
    let sha = footer
        .strip_prefix("[full output: blob ")
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("no blob footer: {text}"));
    assert!(text.chars().count() < 600, "cut: {}", text.chars().count());
    let folder = env.db_path().parent().unwrap().to_path_buf();
    let whole = String::from_utf8(teff_store::blobs::get(&folder, sha).unwrap()).unwrap();
    assert!(whole.contains("line 1 padded") || whole.contains("line 0 padded"), "{whole}");
    assert!(whole.contains("line 199 padded out text"), "{whole}");
    assert!(whole.len() > text.len());
    finish(front, handle).await;
}

#[tokio::test]
async fn a_command_past_its_timeout_is_killed_with_its_children() {
    let tmp = tempfile::tempdir().unwrap();
    let db = teff_store::Db::open(&tmp.path().join("teff.db")).unwrap();
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30 & sleep 30"
    };
    let started = Instant::now();
    let done = run::execute(&db, tmp.path(), tmp.path(), "timeout-session", command, Duration::from_millis(800), 4000)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    assert_eq!(done.exit, None);
    assert!(done.header.starts_with("timed out after"), "{}", done.header);
}

/// A policy that answers one verdict and counts what the command calls.
struct Spy {
    verdict: Verdict,
    checks: AtomicUsize,
    remembered: AtomicUsize,
    observed: AtomicUsize,
    seen: Mutex<Vec<(String, Role, PermissionMode)>>,
}

impl Spy {
    fn new(verdict: Verdict) -> Arc<Self> {
        Arc::new(Spy {
            verdict,
            checks: AtomicUsize::new(0),
            remembered: AtomicUsize::new(0),
            observed: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        })
    }
}

impl Permissions for Spy {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async move {
            self.checks.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().await.push((req.tool.to_string(), req.role, req.mode));
            self.verdict.clone()
        })
    }

    fn observe(&self, _req: &PermissionRequest<'_>, _decision: teff_core::protocol::ApprovalDecision) {
        self.observed.fetch_add(1, Ordering::SeqCst);
    }

    fn remember(&self, _req: &PermissionRequest<'_>) {
        self.remembered.fetch_add(1, Ordering::SeqCst);
    }

    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }

    fn set_mode(&self, _mode: PermissionMode) -> Result<(), String> {
        Ok(())
    }
}

fn with_spy(env: &Env, spy: &Arc<Spy>) -> (FrontEnd, teff_core::session::SessionHandle) {
    let p = spy.clone();
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.permissions(p);
    })
}

#[tokio::test]
async fn a_deny_rule_and_the_hard_gate_refuse_and_nothing_runs() {
    let env = Env::new();
    config(&env, "[permissions]\ndeny = [\"shell(echo*)\"]\n");
    let (mut front, handle) = plain(&env);
    started(&mut front).await;

    let text = last_text(&shell(&mut front, "echo hi > marker.txt").await);
    assert!(text.starts_with("refused:"), "{text}");
    assert!(text.contains("denied by permissions.deny: shell(echo*)"), "{text}");
    assert!(!env.root.join("marker.txt").exists(), "the side effect did not happen");

    let text = last_text(&shell(&mut front, "cp a /usr/bin/a").await);
    assert!(text.starts_with("refused:") && text.contains("hard gate"), "{text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn ask_and_allow_verdicts_run_without_a_prompt() {
    for verdict in [
        Verdict::Ask { reason: "not allow-listed".into() },
        Verdict::Allow { by: Approval::Mode },
    ] {
        let env = Env::new();
        config(&env, "");
        let spy = Spy::new(verdict.clone());
        let (mut front, handle) = with_spy(&env, &spy);
        started(&mut front).await;
        let mut events = Vec::new();
        if matches!(verdict, Verdict::Allow { .. }) {
            front.ops.send(Op::SetMode { mode: PermissionMode::Yolo }).await.unwrap();
            events.extend(until(&mut front, |e| matches!(e, Event::ModeChanged { .. })).await);
        }
        events.extend(shell(&mut front, "echo ran-here").await);
        assert!(last_text(&events).contains("ran-here"), "{verdict:?}: {events:?}");
        assert!(
            !events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })),
            "{verdict:?}: {events:?}"
        );
        finish(front, handle).await;
    }
}

#[tokio::test]
async fn one_check_and_no_remember_or_observe_per_run() {
    let env = Env::new();
    config(&env, "");
    let spy = Spy::new(Verdict::Ask { reason: "ask".into() });
    let (mut front, handle) = with_spy(&env, &spy);
    started(&mut front).await;
    shell(&mut front, "echo a").await;
    assert_eq!(spy.checks.load(Ordering::SeqCst), 1);
    shell(&mut front, "echo b").await;
    assert_eq!(spy.checks.load(Ordering::SeqCst), 2);
    assert_eq!(spy.remembered.load(Ordering::SeqCst), 0);
    assert_eq!(spy.observed.load(Ordering::SeqCst), 0);
    let seen = spy.seen.lock().await.clone();
    assert_eq!(seen[0], ("shell".to_string(), Role::Orchestrator, PermissionMode::Manual));
    finish(front, handle).await;
}

#[tokio::test]
async fn empty_args_complain_with_the_usage_and_the_command_is_orchestrator_only() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |b| {
        let command = b.get::<Registry>().unwrap().find("shell").expect("user_shell::install registers /shell");
        assert!(command.spec().orchestrator_only);
        assert_eq!(command.spec().usage, "/shell [!]<command> [--mask]");
    });
    started(&mut front).await;
    for args in ["", "   "] {
        let events = shell(&mut front, args).await;
        assert!(
            matches!(events.last(), Some(Event::Error { message }) if message == "usage: /shell [!]<command> [--mask]"),
            "{events:?}"
        );
    }
    for args in ["!", "! "] {
        let events = shell(&mut front, args).await;
        assert!(
            matches!(events.last(), Some(Event::Error { message }) if message == "type a command after !"),
            "{events:?}"
        );
    }
    finish(front, handle).await;
}
