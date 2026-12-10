//! A reviewer rejection with only minor issues passes with a warning; a blocker, major or unknown severity still fails (ADR 0023).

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
use serde_json::{Value, json};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, Tool, ToolProvider};
use teff_gate::ask::Use;

/// An acceptance command that is in the contract and also writes a file outside the write set.
const SIDE: &str = "echo hi > side.txt";

fn ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    })
}

fn task(verification: &str) -> Value {
    json!({
        "id": "T1", "title": "task T1", "steps": ["make the change"],
        "write_set": ["a.txt"], "verification": [verification],
        "requirements": ["it works"], "files": [], "est_lines": 20
    })
}

fn init_git(root: &Path) {
    let out = Command::new("git").arg("-C").arg(root).args(["init", "-q", "-b", "main"]).output().expect("git runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for args in [["config", "user.name", "t"], ["config", "user.email", "t@t"], ["config", "commit.gpgsign", "false"]] {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    let identity = ["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"];
    let out = Command::new("git").arg("-C").arg(root).args(identity).args(["commit", "-q", "--allow-empty", "-m", "base"]).output().expect("git runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn writes_a_and_runs(command: Option<&str>) -> Vec<teff_provider::StreamEvent> {
    let mut calls = vec![("w", "write", json!({"path": "a.txt", "content": "hello"}))];
    if let Some(command) = command {
        calls.push(("s", "shell", json!({"command": command})));
    }
    tool_reply("", &calls)
}

/// Test-only: gives a writing subagent the shell tool, which the builtin tools withhold from workers.
struct WorkerShell(Arc<teff_core::tools::BuiltinTools>);

impl ToolProvider for WorkerShell {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 0 || !agent.writes {
            return Vec::new();
        }
        let top = AgentInfo { depth: 0, ..agent.clone() };
        self.0.tools(&top).into_iter().filter(|t| t.def().name == "shell").collect()
    }
}

struct Ran {
    events: Vec<Event>,
    env: Env,
}

/// One planned turn, ended after the time the pipeline tests allow.
async fn planned(script: ScriptedProvider) -> Ran {
    let env = Env::new();
    init_git(&env.root);
    configure(&env.home(), "auto", "", Some(json!({"agents": {"message_timeout_s": 0}})));
    let o = open(&env.home(), &env.root, Fleet::single(script), ask(), Approvals::DenyAll, |b| {
        let builtin = b.get::<teff_core::tools::BuiltinTools>().expect("the builtin tools are wired");
        b.tools(Arc::new(WorkerShell(builtin)));
    });
    let (mut front, handle) = (o.front, o.handle);
    let events = tokio::time::timeout(Duration::from_secs(30), async {
        started(&mut front).await;
        run_turn(&mut front, "add the feature").await
    })
    .await
    .expect("the turn ended");
    finish(front, handle).await;
    Ran { events, env }
}

fn outcomes(ran: &Ran) -> Vec<Vec<String>> {
    rows(&ran.env.db(), "SELECT role, outcome FROM routing_outcomes ORDER BY attempt")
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

// Fails today: a rejection fails the task, so the fix attempt asks for replies the script does not have.
#[tokio::test]
async fn a_rejection_with_only_minor_issues_passes_with_a_warning() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task("echo verify")]),
        text_reply("planned"),
        writes_a_and_runs(None),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("minor", "a.txt:1", "the name could be clearer")])),
    ]);
    let ran = planned(script.clone()).await;
    assert!(errors(&ran.events).is_empty(), "{:?}", ran.events);
    assert_eq!(outcomes(&ran), vec![vec!["worker".to_string(), "success".into()]]);
    let warning = texts(&ran.events).into_iter().find(|t| t.starts_with("review (minor):")).expect("the minor warning");
    assert!(warning.contains("the name could be clearer"), "{warning}");
    assert_eq!(script.remaining(), 0, "no fix attempt ran");
}

// A major issue, and a blocker, still fail the first attempt and use the fix attempt.
#[tokio::test]
async fn a_rejection_with_a_major_issue_fails() {
    for severity in ["major", "blocker"] {
        let script = ScriptedProvider::new(vec![
            wk::plan_call("p", "change a", vec![task("echo verify")]),
            text_reply("planned"),
            writes_a_and_runs(None),
            text_reply(&worker_ret(&["a.txt"], "changed a")),
            text_reply(&reviewer_ret(false, &[(severity, "a.txt:1", "wrong result")])),
            text_reply(&worker_ret(&["a.txt"], "fixed a")),
            text_reply(&reviewer_ret(true, &[])),
        ]);
        let ran = planned(script.clone()).await;
        assert!(errors(&ran.events).is_empty(), "{severity:?}: {:?}", ran.events);
        assert_eq!(outcomes(&ran)[0], ["worker", "failure"], "severity {severity:?}");
        assert!(!texts(&ran.events).iter().any(|t| t.starts_with("review (minor):")), "severity {severity:?}");
        assert_eq!(script.remaining(), 0, "severity {severity:?}");
    }
}

// An audit blocker fails the task even when the reviewer's only issues are minor.
#[tokio::test]
async fn an_audit_blocker_still_fails_when_the_review_is_minor_only() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task(SIDE)]),
        text_reply("planned"),
        writes_a_and_runs(Some(SIDE)),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("minor", "a.txt:1", "the name could be clearer")])),
        text_reply(&worker_ret(&["a.txt"], "kept side.txt out of the diff")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let ran = planned(script.clone()).await;
    assert!(errors(&ran.events).is_empty(), "{:?}", ran.events);
    assert_eq!(outcomes(&ran)[0], ["worker", "failure"]);
    assert_eq!(script.remaining(), 0);
}
