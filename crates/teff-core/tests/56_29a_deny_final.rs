//! A `permissions.deny` rule is final: the action is refused and nobody is asked.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::*;
use serde_json::json;
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_store::rows;

/// One turn with every approval refused: the events and the number of prompts.
async fn refused_turn(front: &mut FrontEnd, prompt: &str) -> (Vec<Event>, usize) {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: prompt.into() }).await.unwrap();
    let (mut events, mut asked) = (Vec::new(), 0);
    loop {
        let event = next(front).await;
        if let Event::ApprovalRequested { request, .. } = &event {
            asked += 1;
            let request = request.clone();
            front.ops.send(Op::Approval { request, decision: ApprovalDecision::Deny }).await.unwrap();
        }
        let done = matches!(event, Event::TurnEnded { .. });
        events.push(event);
        if done {
            return (events, asked);
        }
        assert!(asked < 20, "the turn does not end");
    }
}

fn results(env: &Env, session: &str) -> String {
    let session = session.to_string();
    let messages = env.db().read(move |c| rows::messages(c, &session)).unwrap();
    messages.iter().filter(|m| m.role == "tool").filter_map(|m| m.content.clone()).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn a_deny_rule_asks_no_question() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[permissions]\ndeny = [\"shell(rm *)\"]\n[plan]\nenforce=false\n").unwrap();
    std::fs::write(env.root.join("keep.txt"), "keep\n").unwrap();
    let call = tool_reply("", &[("r", "shell", json!({"command": "rm keep.txt"}))]);
    let script = ScriptedProvider::new(vec![call, text_reply("I stopped.")]);
    let (mut front, handle) = session(&env, script);
    let (id, _) = start(&mut front).await;
    let (_, asked) = refused_turn(&mut front, "clean up").await;
    finish(front, handle).await;
    let text = results(&env, &id.0);
    assert_eq!(asked, 0, "a deny rule is final, no question: {text}");
    assert!(text.contains("deny rule shell(rm *)"), "the rule is named: {text}");
    assert!(env.root.join("keep.txt").exists(), "the command did not run");
}
