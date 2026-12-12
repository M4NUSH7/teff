//! Every refusal of the tool guard, the shell tool and the agent loop names the allowed next step.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use loop_common::{FnHook, finish, run_turn, started};
use serde_json::json;
use teff_core::agents::{Access, Network};
use teff_core::hooks::{HookDecision, HookKind, HookReply};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{self, ActionError};
use teff_core::tools::guard::{check_hard, check_lease, check_read, check_unit};
use tools_common::{refusal, session_tools, tool as tool_named};

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn access(f: impl FnOnce(&mut Access)) -> Arc<Access> {
    let mut a = Access { tools: list(&["*"]), read: list(&["**"]), write: list(&["**"]), exec: list(&["*"]), network: Network::Hosts(list(&["*"])), mcp: Vec::new() };
    f(&mut a);
    Arc::new(a)
}

/// The text of a guard refusal.
fn text(result: Result<(), ActionError>) -> String {
    refusal(result.expect_err("the guard refuses"))
}

/// The seven guard refusals and the text each one had before the step was added.
fn guard_cases() -> Vec<(&'static str, String, String)> {
    let env = tools_common::Env::new();
    let mut out = Vec::new();
    let cx = env.cx("c1");

    let git = env.root.join(".git/config");
    out.push(("git_folder", text(check_hard(&cx, &env.home, &git)), "the .git folder is off limits".to_string()));
    let own = env.home.join("config.toml");
    out.push(("own_folder", text(check_hard(&cx, &env.home, &own)), "teff's own folder is off limits".to_string()));
    let sot = env.root.join(".teff/sot.toml");
    out.push(("sot_file", text(check_hard(&cx, &env.home, &sot)), ".teff/sot.toml is off limits".to_string()));

    let src = env.root.join("src/a.rs");
    let mut globbed = env.cx("c2");
    globbed.access = Some(access(|a| a.write = list(&["docs/**"])));
    let former = format!("outside agent write globs: {} (not in this agent's write globs)", src.display());
    out.push(("write_globs", text(check_lease(&globbed, &src)), former));

    let leased = env.with_write_set("c3", &["docs/"]);
    out.push(("write_set", text(check_lease(&leased, &src)), format!("outside write_set: {}", src.display())));

    let unit = env.root.join("unit-worktree");
    let mut inside = env.with_write_set("c4", &["src/"]);
    inside.session = teff_core::protocol::SessionId(format!("unit-session-{}", unit.display()));
    let _bound = tool::bind_unit_root(&inside.session, &["src/".to_string()], unit.clone());
    let other = env.root.join("other.txt");
    out.push(("unit_worktree", text(check_unit(&inside, &other)), format!("outside the unit worktree {}: {}", unit.display(), other.display())));

    let mut reading = env.cx("c5");
    reading.access = Some(access(|a| a.read = list(&["docs/**"])));
    out.push(("read_globs", text(check_read(&reading, &src, false)), format!("outside read: {} (not in this agent's read globs)", src.display())));
    out
}

fn split(name: &str, full: &str) -> (String, String) {
    let (reason, step) = full.split_once("; next: ").unwrap_or_else(|| panic!("{name}: no `; next: ` in {full:?}"));
    (reason.to_string(), step.to_string())
}

#[test]
fn every_guard_refusal_names_a_next_step() {
    let all = guard_cases();
    assert_eq!(all.len(), 7);
    for (name, full, _) in &all {
        let (_, step) = split(name, full);
        assert!(!step.is_empty() && !step.contains('\n') && step.chars().count() <= 200, "{name}: {full:?}");
    }
}

#[test]
fn the_reason_before_next_is_unchanged() {
    for (name, full, former) in guard_cases() {
        let (reason, _) = split(name, &full);
        assert_eq!(reason, former, "{name}");
    }
}

fn lease_text(write: &[&str]) -> String {
    let env = tools_common::Env::new();
    let mut cx = env.cx("c1");
    let globs = list(write);
    cx.access = Some(access(move |a| a.write = globs));
    text(check_lease(&cx, &env.root.join("elsewhere/a.rs")))
}

#[test]
fn the_write_globs_step_lists_the_globs() {
    let (_, step) = split("write_globs", &lease_text(&["src/**"]));
    assert!(step.contains("write inside src/**"), "{step}");
    let (_, none) = split("no_globs", &lease_text(&[]));
    assert_eq!(none, "return what you found to the lead, this agent has no write access");
}

#[test]
fn a_long_glob_list_is_cut_at_five() {
    let globs = ["a/**", "b/**", "c/**", "d/**", "e/**", "f/**", "g/**"];
    let (_, step) = split("long", &lease_text(&globs));
    assert!(globs[..5].iter().all(|g| step.contains(g)), "{step}");
    assert!(!step.contains("f/**") && !step.contains("g/**") && step.contains("..."), "{step}");
}

#[test]
fn the_shell_exec_refusal_names_a_next_step() {
    let env = tools_common::Env::new();
    let tools = session_tools(&env);
    let shell = tool_named(&tools, "shell");
    let mut cx = env.cx("c1");
    cx.access = Some(access(|a| a.exec = list(&["cargo check*"])));
    let got = refusal(shell.actions(&json!({"command": "cargo build"}), &cx).unwrap_err());
    assert_eq!(got, "not an allowed command (exec): cargo build; next: run one of the allowed commands, or ask the lead to run it");
}

/// The tool results the last request carried.
fn results_sent(script: &ScriptedProvider) -> Vec<(String, bool)> {
    script
        .requests()
        .last()
        .expect("a second request")
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            teff_provider::Part::ToolResult { content, is_error, .. } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

async fn one_call(name: &str, input: serde_json::Value, hook: Option<Arc<FnHook>>) -> Vec<(String, bool)> {
    let env = loop_common::Env::new();
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", name, input)]), text_reply("done")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        if let Some(hook) = hook {
            b.hook(hook);
        }
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    results_sent(&script)
}

fn denying(reason: Option<&str>) -> Arc<FnHook> {
    let reason = reason.map(str::to_string);
    FnHook::new("deny", &[HookKind::PreTool], move |_| HookReply { decision: Some(HookDecision::Deny), reason: reason.clone(), ..HookReply::default() })
}

#[tokio::test]
async fn an_unknown_tool_names_a_next_step() {
    let got = one_call("x", json!({}), None).await;
    assert_eq!(got, [("unknown tool `x`; next: call one of the tools you were given".to_string(), true)]);
}

#[tokio::test]
async fn a_non_object_input_names_a_next_step() {
    let got = one_call("read", json!("not an object"), None).await;
    assert_eq!(got, [("tool input must be a JSON object; next: pass the arguments as one JSON object".to_string(), true)]);
}

#[tokio::test]
async fn a_hook_denial_without_a_reason_gets_the_default_step() {
    let got = one_call("read", json!({"path": "a.txt"}), Some(denying(None))).await;
    assert_eq!(got, [("denied: denied by a hook; next: change the action the hook named, or ask the user".to_string(), true)]);
}

#[tokio::test]
async fn a_hook_reason_with_next_is_kept_once() {
    let own = one_call("read", json!({"path": "a.txt"}), Some(denying(Some("no reads today; next: ask the owner")))).await;
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].0.matches("next:").count(), 1, "{own:?}");
    assert!(own[0].0.contains("no reads today; next: ask the owner"), "{own:?}");
    let plain = one_call("read", json!({"path": "a.txt"}), Some(denying(Some("no reads today")))).await;
    assert!(plain[0].0.starts_with("denied: no reads today; next: "), "{plain:?}");
}
