//! `Tool::actions` errors at the call site: a guard refusal is a denial, an argument error a
//! failed result.

use crate::loop_common;

use loop_common::*;
use serde_json::json;
use teff_core::protocol::{Event, ToolStatus};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};

#[tokio::test]
async fn a_git_config_edit_refused_by_the_guard_emits_denied() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".git")).unwrap();
    std::fs::write(env.root.join(".git").join("config"), "[core]\n").unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("e1", "edit", json!({"path": ".git/config", "old": "[core]", "new": "[evil]"}))],
        ),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    started(&mut front).await;
    let events = run_turn(&mut front, "edit the git config").await;
    finish(front, handle).await;

    let denied: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Denied { action, reason } => Some((action.clone(), reason.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        denied,
        [(".git/config".to_string(), "the .git folder is off limits; next: use the git tool or ask the user to run the git command".to_string())],
        "the target alone, and the reason alone"
    );
    assert!(
        !events.iter().any(|e| matches!(e, Event::ToolFinished { status: ToolStatus::Ok, .. })),
        "nothing ran"
    );
    assert_eq!(
        std::fs::read_to_string(env.root.join(".git").join("config")).unwrap(),
        "[core]\n"
    );
}

/// The tool results the second request carried, as (content, is_error).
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

#[tokio::test]
async fn a_guard_refusal_is_a_denial_the_model_sees() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".git")).unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w1", "write", json!({"path": ".git/HEAD", "content": "x"}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    started(&mut front).await;
    let events = run_turn(&mut front, "write the head").await;
    finish(front, handle).await;
    assert_eq!(
        events.iter().filter(|e| matches!(e, Event::Denied { .. })).count(),
        1,
        "{events:?}"
    );
    assert_eq!(
        results_sent(&script),
        [("denied: the .git folder is off limits; next: use the git tool or ask the user to run the git command".to_string(), true)]
    );
}

#[tokio::test]
async fn an_argument_error_is_a_failed_result_without_a_denial() {
    let env = Env::new();
    std::fs::write(env.root.join("a.txt"), "abc\n").unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("e1", "edit", json!({"path": "a.txt", "old": "", "new": "x"}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    started(&mut front).await;
    let events = run_turn(&mut front, "edit badly").await;
    finish(front, handle).await;
    assert!(!events.iter().any(|e| matches!(e, Event::Denied { .. })), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })), "{events:?}");
    assert_eq!(results_sent(&script), [("`old` must not be empty".to_string(), true)]);
}
