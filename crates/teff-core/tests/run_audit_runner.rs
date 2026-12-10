//! The audit in the task runner: a shell side effect fails the task (phase 15 unit 05, acceptance 7, 8, 9).

mod loop_common;
#[path = "subagents_kit.rs"]
mod kit;
#[path = "workflow_kit.rs"]
mod wk;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::tool::{AgentInfo, Tool, ToolProvider};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_gate::ask::Use;

/// An acceptance command that is in the contract and also writes a file outside the write set.
const SIDE: &str = "echo hi > side.txt";

fn ask_with(steps: Option<fn() -> teff_gate::protocol::Answer>) -> Ask {
    Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        Use::StepDone => match steps {
            Some(answer) => answer(),
            None => unsure(),
        },
        _ => unsure(),
    })
}

fn judge_down() -> teff_gate::protocol::Answer {
    panic!("the step judge is down")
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
    assert!(Command::new("git").arg("-C").arg(root).args(["config", "user.name", "t"]).status().expect("git runs").success());
    assert!(Command::new("git").arg("-C").arg(root).args(["config", "user.email", "t@t"]).status().expect("git runs").success());
    assert!(Command::new("git").arg("-C").arg(root).args(["config", "commit.gpgsign", "false"]).status().expect("git runs").success());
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

async fn planned(script: ScriptedProvider, ask: Ask, workflow: Option<Value>) -> Ran {
    let env = Env::new();
    init_git(&env.root);
    configure(&env.home(), "auto", "", workflow);
    let o = open(&env.home(), &env.root, Fleet::single(script), ask, Approvals::DenyAll, |b| {
        let builtin = b.get::<teff_core::tools::BuiltinTools>().expect("the builtin tools are wired");
        b.tools(Arc::new(WorkerShell(builtin)));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    Ran { events, env }
}

/// The stored audit of the first worker.
fn audit_of(ran: &Ran) -> Value {
    let text = &rows(&ran.env.db(), "SELECT audit FROM subagent_runs WHERE agent_id = 'worker-1'")[0][0];
    serde_json::from_str(text).unwrap_or_else(|e| panic!("audit {text}: {e}"))
}

fn kinds(audit: &Value) -> Vec<String> {
    audit["issues"].as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn a_shell_side_effect_outside_the_write_set_fails_the_task() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task(SIDE)]),
        text_reply("planned"),
        writes_a_and_runs(Some(SIDE)),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
        text_reply(&worker_ret(&["a.txt"], "kept side.txt out of the diff")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let ran = planned(script.clone(), ask_with(None), None).await;
    assert!(errors(&ran.events).is_empty(), "{:?}", ran.events);

    let first = audit_of(&ran);
    assert_eq!(first["ok"], json!(false));
    let issue = first["issues"].as_array().unwrap().iter().find(|i| i["kind"] == "outside_write_set").expect("the side effect");
    assert_eq!((issue["severity"].as_str(), issue["location"].as_str()), (Some("blocker"), Some("side.txt")));
    assert!(issue["text"].as_str().unwrap().contains("no approved deviation"), "{issue}");

    // The reviewer approved; only the audit failed the first attempt, and the fix brief carries it.
    let outcomes = rows(&ran.env.db(), "SELECT role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(outcomes[0], ["worker", "1", "failure"]);
    let fix = &rows(&ran.env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'implementor-1'")[0][0];
    assert!(fix.contains("blocker side.txt: audit: side.txt changed outside the write set; no approved deviation"), "{fix}");
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn a_writer_inside_its_set_passes_and_its_report_is_stored() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task("echo verify")]),
        text_reply("planned"),
        writes_a_and_runs(None),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let ran = planned(script.clone(), ask_with(None), None).await;
    assert!(errors(&ran.events).is_empty(), "{:?}", ran.events);
    let report = audit_of(&ran);
    assert_eq!(report["ok"], json!(true), "{report}");
    assert_eq!(report["touched"], json!(["a.txt"]));
    assert_eq!(rows(&ran.env.db(), "SELECT role, outcome FROM routing_outcomes"), vec![vec!["worker".to_string(), "success".into()]]);
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn with_the_audit_off_the_same_side_effect_passes_and_nothing_is_written() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task(SIDE)]),
        text_reply("planned"),
        writes_a_and_runs(Some(SIDE)),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let ran = planned(script.clone(), ask_with(None), Some(json!({"agents": {"audit": false}}))).await;
    assert!(errors(&ran.events).is_empty(), "{:?}", ran.events);
    assert_eq!(rows(&ran.env.db(), "SELECT audit FROM subagent_runs WHERE role = 'worker'"), vec![vec!["NULL".to_string()]]);
    assert_eq!(rows(&ran.env.db(), "SELECT role, outcome FROM routing_outcomes"), vec![vec!["worker".to_string(), "success".into()]]);
    assert_eq!(script.remaining(), 0, "no second attempt");
}

#[tokio::test]
async fn a_failing_step_judge_is_a_warning_and_the_task_still_passes() {
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![task("echo verify")]),
        text_reply("planned"),
        writes_a_and_runs(None),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let ran = planned(script.clone(), ask_with(Some(judge_down)), None).await;
    let report = audit_of(&ran);
    assert_eq!(report["ok"], json!(true), "{report}");
    assert!(kinds(&report).contains(&"audit_skipped".to_string()), "{report}");
    assert_eq!(rows(&ran.env.db(), "SELECT role, outcome FROM routing_outcomes"), vec![vec!["worker".to_string(), "success".into()]]);
}
