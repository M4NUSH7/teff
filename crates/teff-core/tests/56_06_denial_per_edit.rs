//! Refusing one edit of a file blocks that edit only, not the file.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::*;
use serde_json::json;
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_store::rows;

const AGAIN: &str = "denied: you said no to this in this turn.";

/// The plan-first write check refuses a mutating call before the approval step; these tests need the ask.
fn unplanned(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\n").unwrap();
}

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

/// One turn of two `write` calls on one file, each prompt refused: the prompt count and the tool results.
async fn two_writes(first: &str, second: &str) -> (usize, String) {
    let env = Env::new();
    unplanned(&env);
    let calls = [
        ("a", "write", json!({"path": "notes.txt", "content": first})),
        ("b", "write", json!({"path": "notes.txt", "content": second})),
    ];
    let script = ScriptedProvider::new(vec![tool_reply("", &calls), text_reply("I stopped.")]);
    let (mut front, handle) = session(&env, script);
    let (id, _) = start(&mut front).await;
    let (_, asked) = refused_turn(&mut front, "take notes").await;
    finish(front, handle).await;
    (asked, results(&env, &id.0))
}

#[tokio::test]
async fn a_different_edit_of_the_same_file_is_still_asked() {
    let (asked, text) = two_writes("first draft\n", "second draft\n").await;
    assert_eq!(asked, 2, "one prompt for each different edit: {text}");
}

#[tokio::test]
async fn the_same_edit_again_is_blocked_without_a_prompt() {
    let (asked, text) = two_writes("first draft\n", "first draft\n").await;
    assert_eq!(asked, 1, "one prompt for the same edit twice: {text}");
    assert!(text.contains(AGAIN), "{text}");
}
