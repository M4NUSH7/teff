//! What the task reviewer is shown and when its own failure costs a fix attempt; the plan's
//! output-only commands.

mod loop_common;
#[path = "subagents_kit.rs"]
mod kit;
#[path = "workflow_kit.rs"]
mod wk;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use kit::*;
use loop_common::*;
use serde_json::json;
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_gate::ask::Use;

fn plan_ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    })
}

/// A wait ends after the time the pipeline tests allow a turn.
async fn bounded<T>(wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), wait).await.expect("the turn ended")
}

async fn planned(env: &Env, script: ScriptedProvider) -> Vec<Event> {
    configure(&env.home(), "auto", "", Some(json!({"agents": {"message_timeout_s": 0}})));
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    events
}

fn init_git(root: &Path) {
    std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "base"]);
}

fn reviewer_brief(env: &Env) -> String {
    rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'reviewer-1'")[0][0].clone()
}

fn texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

// Fails today: the reviewer's goal names no command result and no repo, and its brief says `checks: none`.
#[tokio::test]
async fn the_reviewer_goal_lists_checks_commands_and_the_repo() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    init_git(&env.root);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(planned(&env, script.clone())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let brief = reviewer_brief(&env);
    assert!(brief.contains("echo verify (ok, exit 0)"), "the check and its result: {brief}");
    assert!(brief.contains("git repo: yes, HEAD "), "the repo line: {brief}");
    assert!(brief.contains("checks: echo verify"), "the brief lists the checks: {brief}");
}

// Fails today: a path that is gone stays in the reviewer's context and its goal never says it was removed.
#[tokio::test]
async fn missing_reviewer_files_are_dropped_and_named() {
    let env = Env::new();
    init_git(&env.root);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "delete gone", vec![wk::task("T1", &["gone.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["gone.txt"], "deleted gone.txt")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(planned(&env, script.clone())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let brief = reviewer_brief(&env);
    assert!(!brief.contains(&env.root.join("gone.txt").display().to_string()), "no path that is gone: {brief}");
    assert!(brief.contains("removed: gone.txt"), "{brief}");
}

// Fails today: the reviewer's error is a rejection, so the implementor runs and the reviewer is not re-run first.
#[tokio::test]
async fn a_reviewer_error_does_not_use_the_fix_attempt() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    init_git(&env.root);
    let mut replies = vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
    ];
    for i in 0..8 {
        replies.push(tool_reply("", &[(&format!("r{i}"), "read", json!({"path": "missing.txt"}))]));
    }
    replies.push(text_reply(&reviewer_ret(true, &[])));
    let script = ScriptedProvider::new(replies);
    let events = bounded(planned(&env, script.clone())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let roles: Vec<Role> = events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentStarted { role, .. } => Some(*role),
            _ => None,
        })
        .collect();
    assert_eq!(roles, [Role::Worker, Role::Reviewer, Role::Reviewer], "the implementor never ran");
    assert_eq!(script.remaining(), 0, "the second reviewer used the last reply");
}

// Fails today: no plan filter exists, so the help probe stays and runs.
#[tokio::test]
async fn output_only_commands_are_dropped_from_the_plan() {
    let env = Env::new();
    let probe = "checker --help";
    let redirect = "python check.py --help 2>$null | Out-Null";
    let task = json!({
        "id": "T1", "title": "task T1", "steps": [], "write_set": [],
        "commands": [probe, redirect, "python check.py"], "verification": ["echo verify"],
        "requirements": ["it works"], "files": [], "est_lines": 20
    });
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "run the check", vec![task]), text_reply("planned")]);
    let events = bounded(planned(&env, script)).await;
    let all = texts(&events);
    let dropped = format!("dropped command `{probe}`");
    assert_eq!(all.iter().filter(|t| t.contains(&dropped)).count(), 1, "one finding: {all:?}");
    let ran: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "running" => Some(target.as_str()),
            _ => None,
        })
        .collect();
    assert!(!ran.contains(&probe), "the probe never ran: {ran:?}");
    assert!(ran.contains(&redirect), "a redirect is kept: {ran:?}");
    assert!(ran.contains(&"python check.py"), "the real command stays: {ran:?}");
}
