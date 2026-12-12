//! A `slash = true` agent that `slash::register` skips shows its warning once, at the first turn.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::Path;

use teff_core::protocol::{Event, FrontEnd};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, text_reply};

const CHIEF: &str = "chief: slash needs a base that can run as a sub-agent";
const BASE: &str = "boss: slash needs a base that can run as a sub-agent";

fn write_agent(home: &Path, name: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

/// A session whose global folder holds these agent files, `(file name, text)`, over two plain replies.
fn open(files: &[(&str, &str)]) -> (FrontEnd, SessionHandle, loop_common::Env) {
    let env = loop_common::Env::new();
    kit::configure(&env.home(), "manual", "", None);
    for (name, text) in files {
        write_agent(&env.home(), name, text);
    }
    let script = ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]);
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, |_| {});
    (o.front, o.handle, env)
}

/// Waits for `SessionStarted`, skipping the status notes a session may send before it.
async fn started(front: &mut FrontEnd) {
    loop {
        match loop_common::next_event(front).await {
            Event::SessionStarted { .. } => return,
            Event::StatusNote { .. } => {}
            other => panic!("expected SessionStarted, got {other:?}"),
        }
    }
}

fn errors(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(|e| if let Event::Error { message } = e { Some(message.clone()) } else { None }).collect()
}

fn at(events: &[Event], pred: impl Fn(&Event) -> bool) -> Option<usize> {
    events.iter().position(pred)
}

#[tokio::test]
async fn every_skipped_line_reaches_the_user() {
    // A file named after a command never reaches `register` (the loader refuses it), so a second skipped base stands in.
    let (mut front, handle, _env) = open(&[("orchestrator.chief.toml", "description = \"Another lead\"\nslash = true\n")]);
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "hi").await;
    let warned = at(&events, |e| matches!(e, Event::Error { message } if message == CHIEF));
    let turn = at(&events, |e| matches!(e, Event::TurnStarted { .. })).expect("the turn started");
    assert!(warned.is_some(), "no skip warning in the first turn: {events:?}");
    assert!(warned < Some(turn), "the warning comes before TurnStarted: {events:?}");
    assert_eq!(errors(&events), vec![CHIEF.to_string()]);
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn an_orchestrator_base_reaches_the_user() {
    let (mut front, handle, _env) = open(&[("orchestrator.boss.toml", "description = \"A lead\"\nslash = true\n")]);
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "hi").await;
    let warned = at(&events, |e| matches!(e, Event::Error { message } if message == BASE));
    let turn = at(&events, |e| matches!(e, Event::TurnStarted { .. })).expect("the turn started");
    assert!(warned.is_some(), "no base warning in the first turn: {events:?}");
    assert!(warned < Some(turn), "the warning comes before TurnStarted: {events:?}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn shown_once_per_session() {
    let (mut front, handle, _env) = open(&[
        ("orchestrator.chief.toml", "slash = true\n"),
        ("orchestrator.boss.toml", "slash = true\n"),
    ]);
    started(&mut front).await;
    let first = errors(&loop_common::run_turn(&mut front, "hi").await);
    assert_eq!(first, vec![BASE.to_string(), CHIEF.to_string()], "both in the first turn, in name order");
    let second = loop_common::run_turn(&mut front, "again").await;
    assert!(errors(&second).is_empty(), "the second turn repeats nothing: {second:?}");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn a_registered_agent_makes_no_message() {
    // `chief` is the control: its warning shows the path works, so the silence of the others means something.
    let (mut front, handle, _env) = open(&[
        ("explore.loud.toml", "description = \"Has a row\"\nslash = true\n"),
        ("explore.quiet.toml", "description = \"No slash\"\n"),
        ("orchestrator.chief.toml", "slash = true\n"),
    ]);
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "hi").await;
    assert_eq!(errors(&events), vec![CHIEF.to_string()], "only the control warns: {events:?}");
    loop_common::finish(front, handle).await;
}
