//! Which tools each kind of agent gets, and that each agent has its own instances.

use crate::tools_common;

use serde_json::json;
use teff_core::protocol::Role;
use teff_core::tool::ToolProvider;
use tools_common::*;

#[test]
fn tools_session_gets_all_five() {
    let env = Env::new();
    let tools = env.provider(env.no_rtk(), &[]).tools(&session_agent());
    assert_eq!(names(&tools), ["read", "search", "edit", "write", "shell"]);
}

#[test]
fn tools_writing_subagent_has_no_shell() {
    let env = Env::new();
    let p = env.provider(env.no_rtk(), &[]);
    for role in [Role::Worker, Role::Implementor] {
        assert_eq!(names(&p.tools(&subagent(role, true))), ["read", "search", "edit", "write"]);
    }
}

#[test]
fn tools_read_only_subagent_reads_and_searches() {
    let env = Env::new();
    let p = env.provider(env.no_rtk(), &[]);
    assert_eq!(names(&p.tools(&subagent(Role::Worker, false))), ["read", "search"]);
    assert_eq!(names(&p.tools(&subagent(Role::Utility, false))), ["read", "search"]);
}

#[tokio::test]
async fn tools_reviewer_shell_runs_only_check_commands() {
    let env = Env::new();
    let p = env.provider(env.no_rtk(), &["cargo test", "cargo clippy -- -D warnings"]);
    let tools = p.tools(&subagent(Role::Reviewer, false));
    assert_eq!(names(&tools), ["read", "search", "shell"]);
    let shell = tool(&tools, "shell");
    let cx = env.cx("c1");

    // Exact match after trimming.
    assert!(shell.actions(&json!({"command": "  cargo test \n"}), &cx).is_ok());
    assert!(shell.actions(&json!({"command": "cargo clippy -- -D warnings"}), &cx).is_ok());
    for bad in ["cargo test --all", "cargo", "echo hi", "cargo test; echo hi"] {
        let err = shell.actions(&json!({"command": bad}), &cx).map_err(invalid).unwrap_err();
        assert!(err.contains("not a check command"), "{bad}: {err}");
    }
    let out = run(&shell, json!({"command": "echo hi"}), &cx).await;
    assert_eq!(out.status, teff_core::protocol::ToolStatus::Failed);
    assert!(out.content.contains("not a check command"));
}

#[test]
fn tools_reviewer_with_no_checks_runs_nothing() {
    let env = Env::new();
    let tools = env.provider(env.no_rtk(), &[]).tools(&subagent(Role::Reviewer, false));
    let shell = tool(&tools, "shell");
    assert!(shell.actions(&json!({"command": "cargo test"}), &env.cx("c1")).is_err());
}

#[tokio::test]
async fn tools_each_agent_has_its_own_read_log() {
    let env = Env::new();
    env.write("a.txt", "one\ntwo\n");
    let p = env.provider(env.no_rtk(), &[]);
    let (a, b) = (p.tools(&session_agent()), p.tools(&session_agent()));
    let (ra, rb) = (tool(&a, "read"), tool(&b, "read"));
    let input = json!({"path": "a.txt"});

    run(&ra, input.clone(), &env.cx("c1")).await;
    let again = run(&ra, input.clone(), &env.cx("c2")).await;
    assert!(again.content.starts_with("[unchanged since call c1"), "{}", again.content);
    let other = run(&rb, input, &env.cx("c3")).await;
    assert!(other.content.contains("1\tone"), "a second agent reads in full: {}", other.content);
}
