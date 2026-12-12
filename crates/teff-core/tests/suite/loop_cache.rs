//! Cache stability and the request layout (proposal 5.2).

use crate::loop_common;

use loop_common::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use teff_core::facts::Facts;
use teff_core::protocol::{Op, OutputStyle};
use teff_core::testing::{ScriptedProvider, engine_pair, text_reply, tool_reply};
use teff_provider::{CacheBoundary, ChatRequest, Message, Part};

const NARRATION: &str = "Let me look at that file for you now.";

fn text_of(m: &Message) -> String {
    m.parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn hash_prefix(r: &ChatRequest) -> String {
    let digest = Sha256::digest(format!("{:?}{:?}", r.tools, r.system));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn history(r: &ChatRequest) -> &[Message] {
    &r.messages[..r.messages.len() - 1]
}

async fn four_calls() -> (Vec<ChatRequest>, Env) {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "echo", json!({"text": "a"}))]),
        tool_reply("", &[("c2", "echo", json!({"text": "b"}))]),
        text_reply("done"),
        text_reply("again"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "first").await;
    run_turn(&mut front, "second").await;
    finish(front, handle).await;
    (script.requests(), env)
}

#[tokio::test]
async fn loop_cache_prefix_is_byte_identical_across_calls_and_turns() {
    let (reqs, _env) = four_calls().await;
    assert_eq!(reqs.len(), 4);
    let hashes: Vec<String> = reqs.iter().map(hash_prefix).collect();
    for (i, h) in hashes.iter().enumerate() {
        println!("request {i}: sha256(tools+system) = {h}");
    }
    assert!(hashes.iter().all(|h| *h == hashes[0]));
    for r in &reqs {
        assert_eq!(r.tools, reqs[0].tools);
        assert_eq!(r.system, reqs[0].system);
    }
    for pair in reqs.windows(2) {
        let (a, b) = (history(&pair[0]), history(&pair[1]));
        assert!(b.len() > a.len());
        assert_eq!(&b[..a.len()], a, "each history is a prefix of the next");
    }
    // The dynamic block is only ever the trailing message.
    for r in &reqs {
        let last = text_of(r.messages.last().unwrap());
        assert!(last.contains("date "), "trailing message is the dynamic block: {last}");
        assert!(history(r).iter().all(|m| !text_of(m).contains("· context")));
    }
}

#[tokio::test]
async fn loop_cache_boundaries_follow_the_history() {
    let (reqs, _env) = four_calls().await;
    // The orchestrator's built-in policy is `auto`: the end of the history, and from the second
    // turn on also the end of the previous turn (the message before `second`).
    for r in &reqs[..3] {
        let h = history(r).len();
        assert_eq!(
            r.cache,
            vec![
                CacheBoundary::AfterTools,
                CacheBoundary::AfterSystem,
                CacheBoundary::AfterMessage(h - 1)
            ]
        );
    }
    assert_eq!(reqs[0].cache[2], CacheBoundary::AfterMessage(0));
    let h = history(&reqs[3]).len();
    assert_eq!(
        reqs[3].cache,
        vec![
            CacheBoundary::AfterTools,
            CacheBoundary::AfterSystem,
            CacheBoundary::AfterMessage(h - 2),
            CacheBoundary::AfterMessage(h - 1)
        ]
    );
}

#[tokio::test]
async fn loop_output_style_change_rebuilds_the_prefix_once() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("1"), text_reply("2"), text_reply("3")]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "one").await;
    front
        .ops
        .send(Op::SetOutputStyle {
            style: OutputStyle::Descriptive,
        })
        .await
        .unwrap();
    run_turn(&mut front, "two").await;
    run_turn(&mut front, "three").await;
    finish(front, handle).await;
    let reqs = script.requests();
    assert_ne!(reqs[0].system, reqs[1].system, "the style rebuilds block 1");
    assert_eq!(reqs[1].system, reqs[2].system, "and nothing else changes it");
    assert_eq!(reqs[0].tools, reqs[1].tools);
}

#[tokio::test]
async fn loop_instructions_are_block_four_headed_by_their_path() {
    let env = Env::new();
    std::fs::write(env.root.join("AGENTS.md"), "use tabs\n").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let req = &script.requests()[0];
    assert_eq!(req.system.len(), 3, "block 1, block 3 (the bundled skill index) and block 4");
    let Part::Text(project) = &req.system[2] else { panic!() };
    assert!(project.starts_with("# "), "{project}");
    assert!(project.contains("AGENTS.md") && project.contains("use tabs"));
}

#[tokio::test]
async fn loop_reminder_follows_a_narrating_turn_only() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply(NARRATION, &[("c1", "echo", json!({}))]),
        text_reply("ok"),
        text_reply("quiet"),
        text_reply("quiet again"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "one").await;
    run_turn(&mut front, "two").await;
    run_turn(&mut front, "three").await;
    finish(front, handle).await;
    let reqs = script.requests();
    let last = |i: usize| text_of(reqs[i].messages.last().unwrap());
    assert!(!last(0).contains("Reminder"), "no reminder in the narrating turn itself");
    assert!(!last(1).contains("Reminder"));
    assert!(last(2).contains("Reminder"), "{}", last(2));
    assert!(!last(3).contains("Reminder"), "only the next turn gets it");

    let env_db = std::sync::Arc::new(env.db());
    let facts = Facts::new(env_db).for_turn(&session, 1).unwrap();
    let turn = facts
        .iter()
        .find(|f| f.fact.kind == teff_core::facts::FactKind::Turn)
        .expect("turn fact");
    let d = turn.fact.detail.clone().unwrap();
    assert_eq!(d["narration_chars"], NARRATION.chars().count());
    assert_eq!(d["finding_chars"], 2);
    assert_eq!(d["model_calls"], 2);
    assert_eq!(d["tool_calls"], 1);
    assert_eq!(d["aborted"], false);
}
