//! The task runner the planned turn uses: a worker or implementor per task, the gate, then an
//! independent reviewer; `Manager::run` and `run_many` from a runner.

use crate::loop_common;
use crate::subagents_kit as kit;
use crate::workflow_kit as wk;

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::engine::Turn;
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::subagents::{Manager, SpawnRequest, SubRole, SubagentResult};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_core::workflow::{RoutedTask, TaskReport, TaskRunner, WorkflowState};
use teff_gate::ask::Use;
use teff_gate::plan::Plan;

fn plan_ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    })
}

fn started_roles(events: &[Event]) -> Vec<(String, Role, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentStarted { agent, role, task, .. } => Some((agent.0.clone(), *role, task.as_ref().map(|t| t.0.clone()))),
            _ => None,
        })
        .collect()
}

async fn planned(env: &Env, script: ScriptedProvider, extra: impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static) -> Vec<Event> {
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, extra);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    events
}

#[tokio::test]
async fn a_task_runs_in_a_worker_then_the_reviewer_checks_it() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = planned(&env, script.clone(), |_| {}).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(
        started_roles(&events),
        [
            ("worker-1".into(), Role::Worker, Some("T1".into())),
            ("reviewer-1".into(), Role::Reviewer, Some("T1".into())),
        ]
    );
    // The worker stopped before the review began.
    let order = lifecycle(&events);
    assert!(order.iter().position(|l| l == "stopped worker-1") < order.iter().position(|l| l == "started reviewer-1"), "{order:?}");
    assert_eq!(script.remaining(), 0);

    let db = env.db();
    let briefs = rows(&db, "SELECT agent_id, task_id, brief FROM subagent_runs ORDER BY started_at");
    assert_eq!(briefs[0][..2], ["worker-1", "T1"]);
    assert!(briefs[0][2].starts_with("scope: task T1: task T1. steps: make the change\ntouch only: a.txt\n"), "{}", briefs[0][2]);
    assert!(briefs[0][2].contains("checks: echo verify\n"));
    assert_eq!(briefs[1][..2], ["reviewer-1", "T1"]);
    assert!(briefs[1][2].starts_with("scope: review T1 against: it works; "), "{}", briefs[1][2]);
    assert!(briefs[1][2].contains("git repo: no") && briefs[1][2].contains("touch only: nothing - read-only\n"), "{}", briefs[1][2]);
    // a.txt was never written, so it is named as removed and is not in the reviewer's context.
    assert!(briefs[1][2].contains("removed: a.txt"), "{}", briefs[1][2]);
    assert!(!briefs[1][2].contains(&env.root.join("a.txt").display().to_string()), "a missing file is not context");
    assert_eq!(rows(&db, "SELECT task_id, role, outcome FROM routing_outcomes"), vec![vec!["T1".to_string(), "worker".into(), "success".into()]]);
}

#[tokio::test]
async fn the_reviewer_is_told_about_later_tasks() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a and b", vec![wk::task("T1", &["a.txt"]), wk::task("T2", &["b.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
        text_reply(&worker_ret(&["b.txt"], "changed b")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(planned(&env, script, |_| {})).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let first = &rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'reviewer-1'")[0][0];
    assert!(
        first.starts_with("scope: review T1 against: it works; ")
            && first.contains("; later tasks in this plan do this, so do not judge it here: T2: task T2\n"),
        "{first}"
    );
}

#[tokio::test]
async fn the_last_task_reviewer_is_told_nothing_extra() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a and b", vec![wk::task("T1", &["a.txt"]), wk::task("T2", &["b.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
        text_reply(&worker_ret(&["b.txt"], "changed b")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(planned(&env, script, |_| {})).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let last = &rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'reviewer-2'")[0][0];
    assert!(last.starts_with("scope: review T2 against: it works; "), "{last}");
    assert!(last.contains("git repo: no") && last.contains("touch only"), "{last}");
    assert!(!last.contains("later tasks"), "{last}");
}

#[tokio::test]
async fn the_reviewer_runs_once_after_the_last_task_when_review_is_per_plan() {
    let env = Env::new();
    configure(&env.home(), "manual", "", Some(json!({"review": {"when": "per_plan"}})));
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a and b", vec![wk::task("T1", &["a.txt"]), wk::task("T2", &["b.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&worker_ret(&["b.txt"], "changed b")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = planned(&env, script.clone(), |_| {}).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let roles: Vec<Role> = started_roles(&events).into_iter().map(|(_, r, _)| r).collect();
    assert_eq!(roles, [Role::Worker, Role::Worker, Role::Reviewer]);
    let reviewer = &rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'reviewer-1'")[0][0];
    assert!(reviewer.starts_with("scope: review T1, T2 against: it works; it works; "), "{reviewer}");
    for file in ["a.txt", "b.txt"] {
        assert!(reviewer.contains(&format!("removed: {file}")), "{file} named as removed in {reviewer}");
        assert!(!reviewer.contains(&env.root.join(file).display().to_string()), "{file} is not context: {reviewer}");
    }
}

#[tokio::test]
async fn a_rejected_task_goes_to_the_implementor_with_the_issues_and_is_reviewed_again() {
    let env = Env::new();
    // the places the scripted reports name
    std::fs::write(env.root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("major", "a.txt:3", "off by one")])),
        text_reply(&worker_ret(&["a.txt"], "fixed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = planned(&env, script.clone(), |_| {}).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let roles: Vec<Role> = started_roles(&events).into_iter().map(|(_, r, _)| r).collect();
    assert_eq!(roles, [Role::Worker, Role::Reviewer, Role::Implementor, Role::Reviewer]);
    let fix = &rows(&env.db(), "SELECT brief FROM subagent_runs WHERE agent_id = 'implementor-1'")[0][0];
    assert!(fix.contains("fix these review issues: major a.txt:3: off by one"), "{fix}");
    let outcomes = rows(&env.db(), "SELECT role, attempt, outcome FROM routing_outcomes ORDER BY attempt");
    assert_eq!(outcomes[0], ["worker", "1", "failure"]);
    assert_eq!(outcomes[1], ["implementor", "2", "success"]);
}

#[tokio::test]
async fn a_reviewer_that_returns_nothing_valid_fails_the_task() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply("looks fine to me"),
        text_reply("still prose"),
        text_reply("no json again"),
        text_reply("no json at all"),
    ]);
    let events = planned(&env, script.clone(), |_| {}).await;
    let text = events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("task T1 failed, the reviewer erred twice"), "{text}");
    assert!(text.contains("the reviewer returned nothing valid: return dropped"), "{text}");
}

#[tokio::test]
async fn a_bad_reviewer_return_after_a_low_yes_says_so() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    // The review gate says yes with a low weight: its requirement answer fails at 0.1.
    let ask: Ask = Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Requirement => wk::noul(0.1, false),
        Use::Coverage | Use::Scope => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    });
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply("looks fine to me"),
        text_reply("still prose"),
        text_reply("no json again"),
        text_reply("no json at all"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script), ask, Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    let text = events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("the gate has doubts about task T1"), "the low yes warned: {text}");
    assert!(text.contains("the reviewer returned nothing valid: return dropped"), "{text}");
}

struct Many {
    manager: Arc<Manager>,
    seen: Arc<Mutex<Vec<SubagentResult>>>,
}

impl TaskRunner for Many {
    fn run<'a>(&'a self, t: &'a mut Turn<'_>, _plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            let request = |i: usize| SpawnRequest {
                role: SubRole::Explore,
                task: None,
                goal: format!("look {i}"),
                context: Vec::new(),
                write_set: Vec::new(),
                checks: Vec::new(),
                commands: Vec::new(),
                agent: None,
            };
            let results = if task.task.id == "T1" {
                self.manager.run_many(t, (1..=3).map(request).collect()).await
            } else {
                vec![self.manager.run(t, request(4)).await]
            };
            self.seen.lock().unwrap().extend(results);
            TaskReport { ok: true, summary: "ok".into(), changed: Vec::new(), review: None, gate: None, deferred: Vec::new() }
        })
    }
}

#[tokio::test]
async fn run_many_returns_in_request_order_under_the_cap_and_run_returns_one() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 2\n", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "two tasks", vec![wk::task("T1", &["a.txt"]), wk::task("T2", &["b.txt"])]),
        text_reply("planned"),
        text_reply(&explore_ret("r1")),
        text_reply(&explore_ret("r2")),
        text_reply(&explore_ret("r3")),
        text_reply(&explore_ret("r4")),
    ]);
    let seen: Arc<Mutex<Vec<SubagentResult>>> = Arc::default();
    let sink = seen.clone();
    let events = planned(&env, script.clone(), move |b| {
        let manager = b.get::<Manager>().expect("installed");
        b.get::<WorkflowState>().expect("installed").set_runner(Arc::new(Many { manager, seen: sink }));
    })
    .await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let seen = seen.lock().unwrap();
    let agents: Vec<_> = seen.iter().map(|r| r.agent.0.as_str()).collect();
    assert_eq!(agents, ["explore-1", "explore-2", "explore-3", "explore-4"]);
    assert!(seen.iter().all(|r| r.ok && r.ret.is_some()));
    let order = lifecycle(&events);
    let mut running = 0i32;
    for line in &order {
        if line.starts_with("started ") {
            running += 1;
        } else if line.starts_with("stopped ") {
            running -= 1;
        }
        assert!((0..=2).contains(&running), "at most 2 run at once: {order:?}");
    }
    assert_eq!(order.iter().filter(|l| l.starts_with("started ")).count(), 4);
}

const MADE: &str = "echo made > made.txt";

/// A task with no write set and no steps that declares `commands`.
fn command_task(commands: &[&str]) -> Value {
    json!({
        "id": "T1", "title": "task T1", "steps": [],
        "write_set": [], "commands": commands, "verification": ["echo verify"],
        "requirements": ["it works"], "files": [], "est_lines": 20
    })
}

fn init_git(root: &Path) {
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("git runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["add", ".gitignore"]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-q", "--allow-empty", "-m", "base"]);
}

/// The requests the task's writer made: its brief opens with `scope: task T1`.
fn writer_requests(script: &ScriptedProvider) -> Vec<teff_provider::ChatRequest> {
    script.requests().into_iter().filter(|r| request_text(r).contains("scope: task T1")).collect()
}

/// A planned turn with permission mode `auto`, a git repo whose ignore file hides `made.txt`.
async fn run_task(env: &Env, script: ScriptedProvider) -> Vec<Event> {
    run_task_in(env, script, "auto").await
}

async fn run_task_in(env: &Env, script: ScriptedProvider, mode: &str) -> Vec<Event> {
    run_task_with(env, script, mode, |_| {}).await
}

async fn run_task_with(
    env: &Env,
    script: ScriptedProvider,
    mode: &str,
    extra: impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static,
) -> Vec<Event> {
    std::fs::write(env.root.join(".gitignore"), "made.txt\n").unwrap();
    init_git(&env.root);
    configure(&env.home(), mode, "", Some(json!({"agents": {"message_timeout_s": 0}})));
    planned(env, script, extra).await
}

/// A command policy asks about (a delete inside the project); `made.txt` is git-ignored.
const DELETE: &str = "rm made.txt";

/// A task that writes `files` and declares `commands`.
fn edit_task(files: &[&str], commands: &[&str]) -> Value {
    let mut task = command_task(commands);
    task["write_set"] = json!(files);
    task["steps"] = json!(["edit the files"]);
    task
}

fn all_text(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("
")
}

fn running(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "running" => Some(target.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_commands_only_task_makes_no_model_call() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "make the file", vec![command_task(&[MADE])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(env.root.join("made.txt").exists(), "the declared command ran");
    assert_eq!(running(&events), [MADE]);
    assert_eq!(script.remaining(), 0);
    assert!(started_roles(&events).is_empty(), "no writer and no reviewer started: {events:?}");
    assert!(script.requests().iter().all(|r| !request_text(r).contains("scope: ")), "no brief was sent");
    let db = env.db();
    assert_eq!(rows(&db, "SELECT COUNT(*) FROM subagent_runs"), vec![vec!["0".to_string()]]);
    assert_eq!(rows(&db, "SELECT task_id, outcome FROM routing_outcomes"), vec![vec!["T1".to_string(), "success".into()]]);
}

#[tokio::test]
async fn declared_commands_run_after_the_edits() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "copy a", vec![edit_task(&["a.txt", "copy.txt"], &["cat a.txt > copy.txt"])]),
        text_reply("planned"),
        tool_reply("", &[("w", "write", json!({"path": "a.txt", "content": "hello
"}))]),
        text_reply(&worker_ret(&["a.txt"], "wrote a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let copy = std::fs::metadata(env.root.join("copy.txt")).expect("the command ran");
    assert!(copy.len() > 0, "the command read the file the writer wrote");
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn a_declared_delete_runs_headless_in_auto() {
    let env = Env::new();
    std::fs::write(env.root.join("made.txt"), "old").unwrap();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "remove the file", vec![command_task(&[DELETE])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(!env.root.join("made.txt").exists(), "the declared delete ran");
    assert!(!all_text(&events).contains("no one to approve"), "nothing was refused");
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn a_declared_delete_is_refused_in_manual_headless() {
    let env = Env::new();
    std::fs::write(env.root.join("made.txt"), "old").unwrap();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "remove the file", vec![command_task(&[DELETE])]),
        text_reply("planned"),
    ]);
    let events = run_task_in(&env, script.clone(), "manual").await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains("no one to approve (headless)"), "{text}");
    assert!(env.root.join("made.txt").exists(), "the delete did not run");
    assert!(running(&events).is_empty(), "a refused command never starts");
}

#[tokio::test]
async fn a_denied_declared_command_does_not_run() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "write inside git", vec![command_task(&["echo x > .git/marker.txt"])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains(".git internals"), "the policy's reason is kept: {text}");
    assert!(!env.root.join(".git").join("marker.txt").exists(), "the denied command did not run");
    assert!(running(&events).is_empty(), "a denied command never starts");
}

#[tokio::test]
async fn a_writer_has_no_shell_even_with_commands() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![edit_task(&["a.txt"], &[MADE])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let writer = writer_requests(&script);
    assert!(!writer.is_empty(), "the writer ran");
    assert!(writer.iter().all(|r| has_tool(r, "write") && !has_tool(r, "shell")), "a writer has no shell");
    assert!(request_text(&writer[0]).contains(&format!("the harness runs: {MADE}; do not run them")), "the brief says who runs it");
    assert!(env.root.join("made.txt").exists(), "the harness ran the command after the writer");
}

/// A command task whose verification is `check`.
fn checked_task(commands: &[&str], check: &str) -> Value {
    let mut task = command_task(commands);
    task["verification"] = json!([check]);
    task
}

fn outcomes(env: &Env) -> Vec<Vec<String>> {
    rows(&env.db(), "SELECT attempt, outcome FROM routing_outcomes ORDER BY attempt")
}

#[tokio::test]
async fn every_declared_command_runs_after_one_fails() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "fail then make", vec![command_task(&["exit 3", MADE])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(env.root.join("made.txt").exists(), "the command after the failed one ran");
    assert_eq!(running(&events), ["exit 3", MADE]);
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn a_failed_command_with_passing_verification_passes() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "run a failing command", vec![command_task(&["exit 3"])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    let text = all_text(&events);
    assert!(!text.contains("failed review"), "{text}");
    assert!(text.contains("warning: declared command failed: exit 3: "), "one warning line: {text}");
    assert_eq!(outcomes(&env), [vec!["1".to_string(), "success".into()]]);
    assert_eq!(running(&events), ["exit 3"], "no fix attempt");
}

#[tokio::test]
async fn a_failed_command_with_failing_verification_fails() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "run a failing command", vec![checked_task(&["exit 3"], "exit 1")]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains("declared command failed: exit 3: "), "the failure carries the command and its detail: {text}");
    assert_eq!(running(&events), ["exit 3", "exit 3"], "a failed command runs again on the fix attempt");
}

#[tokio::test]
async fn a_fix_attempt_skips_a_command_that_succeeded() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "make then fail", vec![checked_task(&[MADE, "exit 3"], "exit 1")]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(all_text(&events).contains("task T1 failed review twice"));
    assert_eq!(running(&events), [MADE, "exit 3", "exit 3"], "the fix attempt runs only the failed command");
}

#[tokio::test]
async fn a_hook_can_deny_a_declared_command() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "make the file", vec![command_task(&[MADE])]),
        text_reply("planned"),
    ]);
    let events = run_task_with(&env, script.clone(), "auto", |b| {
        b.hook(FnHook::new("deny-made", &[teff_core::hooks::HookKind::PreTool], |ev| match ev {
            teff_core::hooks::HookEvent::PreTool { tool, input, .. } if tool.as_str() == "shell" && input.to_string().contains("made.txt") => {
                teff_core::hooks::HookReply {
                    decision: Some(teff_core::hooks::HookDecision::Deny),
                    reason: Some("no made files".into()),
                    ..Default::default()
                }
            }
            _ => teff_core::hooks::HookReply::default(),
        }));
    })
    .await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains("no made files"), "the hook's reason is kept: {text}");
    assert!(!env.root.join("made.txt").exists(), "the denied command did not run");
    assert!(running(&events).is_empty(), "a denied command never starts");
    assert_eq!(
        rows(&env.db(), "SELECT tool, status FROM tool_calls WHERE tool = 'shell'"),
        [vec!["shell".to_string(), "denied".into()], vec!["shell".to_string(), "denied".into()]],
        "each denied attempt leaves a row"
    );
}

#[tokio::test]
async fn a_declared_command_writes_a_tool_call_row() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "make the file", vec![command_task(&[MADE])]),
        text_reply("planned"),
    ]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let db = env.db();
    assert_eq!(
        rows(&db, "SELECT tool, status, exit_code FROM tool_calls WHERE tool = 'shell'"),
        [vec!["shell".to_string(), "ok".into(), "0".into()]]
    );
    let input = rows(&db, "SELECT input FROM tool_calls WHERE tool = 'shell'");
    assert!(input[0][0].contains("made.txt"), "{input:?}");
}

#[tokio::test]
async fn a_commands_only_task_is_audited() {
    let env = Env::new();
    let mut task = command_task(&["echo x > other.txt"]);
    task["write_set"] = json!([]);
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "write a stray file", vec![task]), text_reply("planned")]);
    let events = run_task(&env, script.clone()).await;
    assert!(started_roles(&events).is_empty(), "no writer: {events:?}");
    assert_eq!(
        outcomes(&env),
        [vec!["1".to_string(), "failure".into()], vec!["2".to_string(), "failure".into()]],
        "the stray file is still there on the fix attempt, so the audit blocks it again"
    );
}

#[tokio::test]
async fn a_change_outside_the_write_set_by_a_command_is_a_blocker() {
    let env = Env::new();
    let mut task = command_task(&["echo x > a.txt; echo x > other.txt"]);
    task["write_set"] = json!(["a.txt"]);
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "write two files", vec![task]), text_reply("planned")]);
    let events = run_task(&env, script.clone()).await;
    assert!(started_roles(&events).is_empty(), "no writer: {events:?}");
    assert_eq!(
        outcomes(&env),
        [vec!["1".to_string(), "failure".into()], vec!["2".to_string(), "failure".into()]],
        "only other.txt is outside the write set, and it stays so"
    );
    assert_eq!(running(&events).len(), 1, "the command succeeded, so the fix attempt skips it");
}

#[tokio::test]
async fn a_task_with_no_steps_is_commands_only() {
    let env = Env::new();
    let mut task = command_task(&[MADE]);
    task["write_set"] = json!(["made.txt"]);
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "make the file", vec![task]), text_reply("planned")]);
    let events = run_task(&env, script.clone()).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(started_roles(&events).is_empty(), "a write set does not bring a writer back: {events:?}");
    assert!(env.root.join("made.txt").exists());
    assert_eq!(script.remaining(), 0);
}

/// A wait in a new test ends after the time the pipeline tests allow a turn.
async fn bounded<T>(wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(TURN, wait).await.expect("the turn ended")
}

#[tokio::test]
async fn a_violation_stays_visible_on_the_fix_attempt() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "write a stray file", vec![command_task(&["echo x > other.txt"])]), text_reply("planned")]);
    let events = bounded(run_task(&env, script.clone())).await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains("other.txt"), "the stray file is named on the fix attempt: {text}");
    assert_eq!(outcomes(&env), [vec!["1".to_string(), "failure".into()], vec!["2".to_string(), "failure".into()]]);
}

#[tokio::test]
async fn a_refused_command_keeps_earlier_successes() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "write then break in", vec![command_task(&["echo x > other.txt", "echo x > .git/marker.txt"])]),
        text_reply("planned"),
    ]);
    let events = bounded(run_task(&env, script.clone())).await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains(".git internals"), "the refusal is kept: {text}");
    assert!(text.contains("other.txt"), "the earlier success was audited: {text}");
    assert_eq!(running(&events), ["echo x > other.txt"], "the fix attempt skips the success and the refusal never starts");
    assert_eq!(
        rows(&env.db(), "SELECT status FROM tool_calls WHERE tool = 'shell' ORDER BY rowid"),
        [vec!["ok".to_string()], vec!["denied".into()], vec!["denied".into()]]
    );
}

#[tokio::test]
async fn a_fix_that_edits_re_runs_the_commands() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![edit_task(&["a.txt"], &[MADE])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("major", "a.txt:3", "off by one")])),
        text_reply(&worker_ret(&["a.txt"], "fixed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = bounded(run_task(&env, script.clone())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(running(&events), [MADE, MADE], "the fix edited a file, so the command ran again");
}

#[tokio::test]
async fn a_failed_command_with_no_verification_fails_the_task() {
    let env = Env::new();
    // T2 lists the same check, so T1's own copy is dropped and nothing verifies T1.
    let (first, mut last) = (command_task(&["exit 3"]), command_task(&[MADE]));
    last["id"] = json!("T2");
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "run a failing command", vec![first, last]), text_reply("planned")]);
    let events = bounded(run_task(&env, script.clone())).await;
    let text = all_text(&events);
    assert!(text.contains("task T1 failed review twice"), "{text}");
    assert!(text.contains("blocker"), "the failed command is a blocker: {text}");
    assert!(text.contains("declared command failed: exit 3: "), "{text}");
    assert_eq!(outcomes(&env), [vec!["1".to_string(), "failure".into()], vec!["2".to_string(), "failure".into()]]);
}

#[tokio::test]
async fn an_empty_write_set_with_steps_has_no_writer() {
    let env = Env::new();
    let mut task = command_task(&[MADE]);
    task["steps"] = json!(["make the file"]);
    let script = ScriptedProvider::new(vec![wk::plan_call("p", "make the file", vec![task]), text_reply("planned")]);
    let events = bounded(run_task(&env, script.clone())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(started_roles(&events).is_empty(), "steps without a write set bring no writer: {events:?}");
    assert!(env.root.join("made.txt").exists());
    assert_eq!(script.remaining(), 0);
}

#[tokio::test]
async fn a_post_tool_hook_sees_a_declared_command() {
    let env = Env::new();
    type HookCalls = Arc<Mutex<Vec<(String, String, Option<i32>)>>>;
    let seen: HookCalls = Arc::default();
    let log = seen.clone();
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "make then fail", vec![command_task(&[MADE, "exit 3"])]),
        text_reply("planned"),
    ]);
    bounded(run_task_with(&env, script.clone(), "auto", move |b| {
        b.hook(FnHook::new("watch", &[teff_core::hooks::HookKind::PostTool], move |ev| {
            if let teff_core::hooks::HookEvent::PostTool { tool, input, status, exit_code, .. } = ev {
                let status = serde_json::to_value(status).unwrap().as_str().unwrap_or_default().to_string();
                log.lock().unwrap().push((tool.clone(), format!("{status} {input}"), *exit_code));
            }
            teff_core::hooks::HookReply::default()
        }));
    }))
    .await;
    let seen: Vec<_> = seen.lock().unwrap().iter().filter(|e| e.0 == "shell").cloned().collect();
    assert_eq!(seen.len(), 2, "one event per command: {seen:?}");
    assert!(seen[0].0 == "shell" && seen[0].1.starts_with("ok ") && seen[0].1.contains("made.txt") && seen[0].2 == Some(0), "{seen:?}");
    assert!(seen[1].1.starts_with("failed ") && seen[1].1.contains("exit 3"), "{seen:?}");
}
