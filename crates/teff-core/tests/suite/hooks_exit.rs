//! Hook exit codes: exit 2 denies on blocking events, `fail_closed` denies failures on `pre_tool` and `pre_git`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use teff_core::config::{self, HookEvent as CfgEvent};
use teff_core::hookrun::HookRunner;
use teff_core::hooks::{Hook, HookDecision, HookEvent, HookReply};
use teff_core::protocol::{CallId, Role, SessionId};
use teff_store::{Db, rows};
use tempfile::TempDir;

/// How a scripted hook behaves: its stdout, its stderr, its exit code, or a long sleep.
#[derive(Clone, Copy, Default)]
struct Script<'a> {
    stdout: &'a str,
    stderr: &'a str,
    code: i32,
    sleep: bool,
}

fn write_script(dir: &TempDir, name: &str, s: Script) -> String {
    let (ext, body) = if cfg!(windows) {
        let mut b = String::new();
        if !s.stdout.is_empty() {
            b += &format!("[Console]::Out.Write('{}')\n", s.stdout);
        }
        if !s.stderr.is_empty() {
            b += &format!("[Console]::Error.Write('{}')\n", s.stderr);
        }
        if s.sleep {
            b += "Start-Sleep -Seconds 30\n";
        }
        b += &format!("exit {}\n", s.code);
        ("ps1", b)
    } else {
        let mut b = String::from("#!/bin/sh\n");
        if !s.stdout.is_empty() {
            b += &format!("printf '%s' '{}'\n", s.stdout);
        }
        if !s.stderr.is_empty() {
            b += &format!("printf '%s' '{}' >&2\n", s.stderr);
        }
        if s.sleep {
            b += "sleep 30\n";
        }
        b += &format!("exit {}\n", s.code);
        ("sh", b)
    };
    let path = dir.path().join(format!("{name}.{ext}"));
    std::fs::write(&path, body).unwrap();
    path.to_string_lossy().into_owned()
}

fn hook(event: CfgEvent, run: String, timeout_ms: u64, fail_closed: bool) -> config::Hook {
    config::Hook {
        event,
        matcher: None,
        run,
        timeout_ms,
        fail_closed,
        agent: None,
    }
}

fn session(name: &str) -> SessionId {
    SessionId(format!("hooks-exit-{name}"))
}

fn pre_tool(name: &str) -> HookEvent {
    HookEvent::PreTool {
        session: session(name),
        turn: 1,
        call: CallId("call".into()),
        role: Role::Orchestrator,
        tool: "shell".into(),
        input: json!({"command": "rm -rf x"}),
    }
}

fn user_prompt(name: &str) -> HookEvent {
    HookEvent::UserPrompt {
        session: session(name),
        turn: 1,
        prompt: "hello".into(),
    }
}

fn pre_git(name: &str) -> HookEvent {
    HookEvent::PreGit {
        session: session(name),
        action: "commit".into(),
        args: vec![],
        message: Some("m".into()),
    }
}

/// A non-blocking event: its hook's decision cannot stop anything.
fn turn_end(name: &str) -> HookEvent {
    HookEvent::TurnEnd {
        session: session(name),
        turn: 1,
    }
}

fn cfg_event(ev: &HookEvent) -> CfgEvent {
    match ev {
        HookEvent::UserPrompt { .. } => CfgEvent::UserPrompt,
        HookEvent::PreTool { .. } => CfgEvent::PreTool,
        HookEvent::PreGit { .. } => CfgEvent::PreGit,
        HookEvent::TurnEnd { .. } => CfgEvent::TurnEnd,
        other => panic!("no config event for {other:?}"),
    }
}

/// Runs one scripted hook on `ev`, bounded by a 30 s test timeout.
async fn run_script(ev: &HookEvent, name: &str, s: Script<'_>, timeout_ms: u64, fail_closed: bool) -> HookReply {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let run = write_script(&tmp, name, s);
    let runner = HookRunner::new(vec![hook(cfg_event(ev), run, timeout_ms, fail_closed)], root, None);
    tokio::time::timeout(Duration::from_secs(30), runner.run(ev))
        .await
        .expect("the hook run is bounded")
}

const ALLOW_JSON: &str = r#"{"decision":"allow"}"#;
const ASK_JSON: &str = r#"{"decision":"ask","reason":"from-json"}"#;
const DENY_JSON: &str = r#"{"decision":"deny","reason":"from-json"}"#;

#[tokio::test]
async fn exit_0_applies_the_stdout_decision() {
    let s = Script { stdout: DENY_JSON, ..Script::default() };
    let reply = run_script(&pre_tool("e0"), "e0", s, 20_000, false).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    assert_eq!(reply.reason.as_deref(), Some("from-json"));
    let quiet = run_script(&pre_tool("e0q"), "e0q", Script::default(), 20_000, true).await;
    assert!(quiet.decision.is_none(), "fail_closed does not deny a clean exit: {quiet:?}");
}

#[tokio::test]
async fn exit_2_denies_with_its_stderr_on_blocking_events() {
    // Stdout says allow; exit 2 wins and the JSON is ignored.
    let s = Script { stdout: ALLOW_JSON, stderr: "rm is not allowed", code: 2, sleep: false };
    for (name, ev) in [("p", pre_tool("e2p")), ("u", user_prompt("e2u")), ("g", pre_git("e2g"))] {
        let reply = run_script(&ev, &format!("e2-{name}"), s, 20_000, false).await;
        assert_eq!(reply.decision, Some(HookDecision::Deny), "{name}: {reply:?}");
        assert_eq!(reply.reason.as_deref(), Some("rm is not allowed"), "{name}");
    }
}

#[tokio::test]
async fn exit_2_without_stderr_names_the_hook() {
    let s = Script { stdout: ALLOW_JSON, code: 2, ..Script::default() };
    let reply = run_script(&pre_tool("e2n"), "e2n", s, 20_000, false).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    let reason = reply.reason.unwrap_or_default();
    assert!(reason.starts_with("hook ") && reason.ends_with(" denied (exit 2)"), "{reason}");
    assert!(reason.contains("e2n"), "{reason}");
}

#[tokio::test]
async fn exit_2_reason_is_cut_to_500_characters() {
    let long = "a".repeat(800);
    let s = Script { stderr: &long, code: 2, ..Script::default() };
    let reply = run_script(&pre_tool("e2l"), "e2l", s, 20_000, false).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    assert_eq!(reply.reason.unwrap_or_default().chars().count(), 500);
}

#[tokio::test]
async fn exit_2_reason_is_the_end_of_a_long_stderr() {
    let long = format!("{}DENIED: writes to etc are forbidden", "d".repeat(5000));
    let s = Script { stderr: &long, code: 2, ..Script::default() };
    let reply = run_script(&pre_tool("e2e"), "e2e", s, 20_000, false).await;
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    let reason = reply.reason.unwrap_or_default();
    assert_eq!(reason.chars().count(), 500, "{reason}");
    assert!(reason.ends_with("DENIED: writes to etc are forbidden"), "{reason}");
}

#[tokio::test]
async fn exit_2_on_a_non_blocking_event_keeps_the_json() {
    let s = Script { stdout: ASK_JSON, stderr: "ignored", code: 2, sleep: false };
    let reply = run_script(&turn_end("e2t"), "e2t", s, 20_000, false).await;
    assert_eq!(reply.decision, Some(HookDecision::Ask), "{reply:?}");
    assert_eq!(reply.reason.as_deref(), Some("from-json"));
}

#[tokio::test]
async fn exit_2_on_a_non_blocking_event_warns_once() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("t.db")).unwrap());
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let s = Script { code: 2, ..Script::default() };
    let run = write_script(&tmp, "warn2", s);
    let runner = HookRunner::new(vec![hook(CfgEvent::TurnEnd, run, 20_000, false)], root, Some(db.clone()));
    for _ in 0..2 {
        let _ = tokio::time::timeout(Duration::from_secs(30), runner.run(&turn_end("e2w")))
            .await
            .expect("bounded");
    }
    db.flush().unwrap();
    let errors = db.read(|c| rows::errors(c, 20)).unwrap();
    let warnings = errors.iter().filter(|e| e.message.contains("cannot block")).count();
    assert_eq!(warnings, 1, "{errors:?}");
}

#[tokio::test]
async fn exit_1_fails_open_unless_fail_closed_on_pre_tool_and_pre_git() {
    let s = Script { stdout: ASK_JSON, stderr: "boom", code: 1, sleep: false };
    for (name, ev) in [("p", pre_tool("e1p")), ("g", pre_git("e1g"))] {
        let open = run_script(&ev, &format!("e1-open-{name}"), s, 20_000, false).await;
        assert_eq!(open.decision, Some(HookDecision::Ask), "{name} open keeps the JSON: {open:?}");
        let closed = run_script(&ev, &format!("e1-closed-{name}"), s, 20_000, true).await;
        assert_eq!(closed.decision, Some(HookDecision::Deny), "{name} closed: {closed:?}");
        let reason = closed.reason.unwrap_or_default();
        assert!(reason.contains("exited") && reason.contains("boom"), "{name}: {reason}");
    }
}

#[tokio::test]
async fn exit_1_with_fail_closed_has_no_effect_elsewhere() {
    let s = Script { stdout: ASK_JSON, code: 1, ..Script::default() };
    for (name, ev) in [("u", user_prompt("e1u")), ("t", turn_end("e1t"))] {
        let reply = run_script(&ev, &format!("e1-else-{name}"), s, 20_000, true).await;
        assert_eq!(reply.decision, Some(HookDecision::Ask), "{name}: {reply:?}");
    }
}

#[tokio::test]
async fn timeout_denies_only_when_fail_closed() {
    let s = Script { sleep: true, ..Script::default() };
    for (name, ev) in [("p", pre_tool("tmp")), ("g", pre_git("tmg"))] {
        let open = run_script(&ev, &format!("tm-open-{name}"), s, 1500, false).await;
        assert!(open.decision.is_none(), "{name} open: {open:?}");
        let closed = run_script(&ev, &format!("tm-closed-{name}"), s, 1500, true).await;
        assert_eq!(closed.decision, Some(HookDecision::Deny), "{name} closed: {closed:?}");
        assert!(closed.reason.unwrap_or_default().contains("timed out"), "{name}");
    }
    let other = run_script(&user_prompt("tmu"), "tm-user", s, 1500, true).await;
    assert!(other.decision.is_none(), "fail_closed has no effect on user_prompt: {other:?}");
}

#[tokio::test]
async fn bad_json_denies_only_when_fail_closed() {
    let s = Script { stdout: "not json", ..Script::default() };
    for (name, ev) in [("p", pre_tool("bjp")), ("g", pre_git("bjg"))] {
        let open = run_script(&ev, &format!("bj-open-{name}"), s, 20_000, false).await;
        assert!(open.decision.is_none(), "{name} open: {open:?}");
        let closed = run_script(&ev, &format!("bj-closed-{name}"), s, 20_000, true).await;
        assert_eq!(closed.decision, Some(HookDecision::Deny), "{name} closed: {closed:?}");
        assert!(closed.reason.unwrap_or_default().contains("invalid JSON"), "{name}");
    }
    let other = run_script(&turn_end("bjt"), "bj-turn", s, 20_000, true).await;
    assert!(other.decision.is_none(), "fail_closed has no effect on turn_end: {other:?}");
}

#[tokio::test]
async fn a_missing_hook_program_denies_only_when_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let missing = tmp.path().join("no-such-hook-program").to_string_lossy().into_owned();
    for (closed, want) in [(false, None), (true, Some(HookDecision::Deny))] {
        let runner = HookRunner::new(vec![hook(CfgEvent::PreTool, missing.clone(), 5000, closed)], root.clone(), None);
        let reply = tokio::time::timeout(Duration::from_secs(30), runner.run(&pre_tool("miss")))
            .await
            .expect("bounded");
        assert_eq!(reply.decision, want, "fail_closed={closed}: {reply:?}");
    }
}

#[tokio::test]
async fn a_deny_from_any_hook_wins_the_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let allow = write_script(&tmp, "m-allow", Script { stdout: ALLOW_JSON, ..Script::default() });
    let guard = write_script(&tmp, "m-guard", Script { stderr: "guard says no", code: 2, ..Script::default() });
    let ask = write_script(&tmp, "m-ask", Script { stdout: ASK_JSON, ..Script::default() });
    let runner = HookRunner::new(
        vec![
            hook(CfgEvent::PreTool, allow, 20_000, false),
            hook(CfgEvent::PreTool, guard, 20_000, false),
            hook(CfgEvent::PreTool, ask, 20_000, false),
        ],
        root,
        None,
    );
    let reply = tokio::time::timeout(Duration::from_secs(60), runner.run(&pre_tool("merge")))
        .await
        .expect("bounded");
    assert_eq!(reply.decision, Some(HookDecision::Deny), "{reply:?}");
    assert_eq!(reply.reason.as_deref(), Some("guard says no"));
}
