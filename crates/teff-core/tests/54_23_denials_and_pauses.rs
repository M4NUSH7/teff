//! A refused action is not asked for again, a blocked run says so, and a limit pause ends.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use commands_common::*;
use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::kernel::resume::{Blocked, exit_code};
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::permission::{PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op, PermissionMode, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, Step, engine_with, text_reply, tool_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, StreamEvent, Usage};
use teff_store::rows;

const RM: &str = "rm -r dist";
const AGAIN: &str = "denied: you said no to this in this turn. Do not ask again; do something else or stop and say what is blocked.";
const THRICE: &str = "denied: you refused this 3 times. /permissions shows how to allow it.";

/// The plan-first write check refuses a mutating call before the approval step; these tests need the ask.
fn unplanned(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce=false\n").unwrap();
}

fn shell(id: &str, command: &str) -> Vec<StreamEvent> {
    tool_reply("", &[(id, "shell", json!({"command": command}))])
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

#[tokio::test]
async fn a_denied_action_is_not_asked_again() {
    let env = Env::new();
    unplanned(&env);
    let calls: Vec<(&str, &str, serde_json::Value)> =
        ["a", "b", "c", "d", "e"].iter().map(|id| (*id, "shell", json!({"command": RM}))).collect();
    let script = ScriptedProvider::new(vec![tool_reply("", &calls), text_reply("I stopped.")]);
    let (mut front, handle) = session(&env, script);
    let (id, _) = start(&mut front).await;
    let (_, asked) = refused_turn(&mut front, "clean up").await;
    finish(front, handle).await;
    assert_eq!(asked, 1, "one prompt for five requests");
    let text = results(&env, &id.0);
    assert!(text.matches(AGAIN).count() >= 2, "{text}");
}

#[tokio::test]
async fn the_same_command_through_a_wrapper_is_the_same() {
    let env = Env::new();
    unplanned(&env);
    let script = ScriptedProvider::new(vec![shell("a", RM), shell("b", "rtk rm -r dist"), text_reply("I stopped.")]);
    let (mut front, handle) = session(&env, script);
    let (id, _) = start(&mut front).await;
    let (_, asked) = refused_turn(&mut front, "clean up").await;
    finish(front, handle).await;
    assert_eq!(asked, 1);
    assert!(results(&env, &id.0).contains(AGAIN));
}

/// Every call asks, reads too.
struct AskAll;

impl Permissions for AskAll {
    fn check<'a>(&'a self, _req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async { Verdict::Ask { reason: "every call asks".into() } })
    }

    fn remember(&self, _req: &PermissionRequest<'_>) {}

    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }

    fn set_mode(&self, _mode: PermissionMode) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn a_refused_read_of_other_lines_is_the_same() {
    let env = Env::new();
    unplanned(&env);
    let read = |id: &'static str, line: u32| tool_reply("", &[(id, "read", json!({"path": "notes.txt", "start_line": line}))]);
    let script = ScriptedProvider::new(vec![read("a", 1), read("b", 2), text_reply("I stopped.")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |b| {
        b.permissions(Arc::new(AskAll));
    });
    let (id, _) = start(&mut front).await;
    let (_, asked) = refused_turn(&mut front, "read the notes").await;
    finish(front, handle).await;
    let text = results(&env, &id.0);
    assert_eq!(asked, 1, "one prompt for one file: {text}");
    assert!(text.contains(AGAIN), "{text}");
}

#[tokio::test]
async fn a_new_turn_asks_once_more() {
    let env = Env::new();
    unplanned(&env);
    let mut script = Vec::new();
    for id in ["a", "b", "c", "d"] {
        script.push(shell(id, RM));
        script.push(text_reply("I stopped."));
    }
    let (mut front, handle) = session(&env, ScriptedProvider::new(script));
    let (id, _) = start(&mut front).await;
    let mut asked = Vec::new();
    for _ in 0..4 {
        asked.push(refused_turn(&mut front, "clean up").await.1);
    }
    finish(front, handle).await;
    assert_eq!(asked, [1, 1, 1, 0], "the third refusal ends the asking");
    let text = results(&env, &id.0);
    assert!(text.contains(THRICE), "{text}");
}

#[tokio::test]
async fn the_turn_ends_after_two_repeats() {
    let env = Env::new();
    unplanned(&env);
    let script = ScriptedProvider::new(vec![shell("a", RM), shell("b", RM), shell("c", RM), text_reply("never asked for")]);
    let (mut front, handle) = session(&env, script.clone());
    start(&mut front).await;
    let (events, asked) = refused_turn(&mut front, "clean up").await;
    finish(front, handle).await;
    assert_eq!(asked, 1);
    assert_eq!(script.remaining(), 1, "the turn ended without another request");
    let shown = format!("{events:?}");
    for part in ["teff stopped asking", "again after you said no.", "tell teff what to do in its place"] {
        assert!(shown.contains(part), "{part}: {events:?}");
    }
    assert!(shown.contains(RM), "{events:?}");
}

/// The blocked state of a run, from its events.
fn blocked(turn: &[Event]) -> Option<String> {
    let mut run = Blocked::default();
    for event in turn {
        run.see(event);
    }
    run.line()
}

#[tokio::test]
async fn headless_exit_is_4_when_blocked() {
    let env = Env::new();
    unplanned(&env);
    let script = ScriptedProvider::new(vec![
        shell("a", RM),
        text_reply("I could not do it."),
        shell("b", "rm -rf build"),
        tool_reply("", &[("c", "echo", json!({"text": "another way"}))]),
        text_reply("Done another way."),
    ]);
    let (mut front, handle) = session(&env, script);
    start(&mut front).await;
    let (every_refused, _) = refused_turn(&mut front, "clean up").await;
    let (one_refused, _) = refused_turn(&mut front, "clean up another way").await;
    finish(front, handle).await;

    let line = blocked(&every_refused).expect("every action was denied");
    assert!(line.starts_with("not done: 1 actions were denied ("), "{line}");
    assert!(line.contains(RM), "{line}");
    assert_eq!(exit_code(None, false, true), 4);
    assert_eq!(blocked(&one_refused), None, "a later success ends the block");
    let headless = include_str!("../../teff/src/headless.rs");
    assert!(headless.contains("Blocked"), "teff run takes its code from the same rule");
}

#[test]
fn old_exit_codes_hold() {
    assert_eq!(exit_code(None, true, false), 1);
    assert_eq!(exit_code(Some("limit"), false, false), 3);
    assert_eq!(exit_code(None, false, false), 0);
}

/// Every answer of the provider is a limit; the pick after it finds no model for a moment.
struct Limited {
    inner: StaticModels,
    hit: AtomicBool,
}

impl Models for Limited {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        if self.hit.swap(false, Ordering::SeqCst) {
            return Err(PickError::Exhausted { until: SystemTime::now() + Duration::from_secs(1) });
        }
        self.inner.pick(role)
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {
        self.hit.store(true, Ordering::SeqCst);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.inner.choices()
    }
}

struct Paused {
    reasons: Vec<String>,
    waits: Vec<u64>,
    events: Vec<Event>,
}

/// One turn against a provider that is always limited, on the paused clock; a fourth wait fails the test.
async fn limited_turn() -> (Paused, ScriptedProvider) {
    let env = Env::new();
    let script = ScriptedProvider::steps((0..40).map(|_| Step::Fail(ProviderError::RateLimited { reset: None })).collect());
    let models = Arc::new(Limited { inner: StaticModels::new(Arc::new(script.clone())), hit: AtomicBool::new(false) });
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        b.models(models);
    });
    start(&mut front).await;
    tokio::time::pause();
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "go".into() }).await.unwrap();
    let mut out = Paused { reasons: Vec::new(), waits: Vec::new(), events: Vec::new() };
    let mut since = tokio::time::Instant::now();
    loop {
        let event = front.events.recv().await.expect("the event channel closed");
        match &event {
            Event::Paused { reason, .. } => {
                out.reasons.push(reason.clone());
                since = tokio::time::Instant::now();
                assert!(out.reasons.len() <= 3, "the pause does not end: {:?}", out.reasons);
            }
            Event::Resumed => out.waits.push(since.elapsed().as_secs()),
            _ => {}
        }
        let done = matches!(event, Event::TurnEnded { .. });
        out.events.push(event);
        if done {
            break;
        }
    }
    tokio::time::resume();
    finish(front, handle).await;
    (out, script)
}

#[tokio::test]
async fn a_pause_ends_after_three_tries() {
    let (paused, script) = limited_turn().await;
    assert_eq!(paused.waits.len(), 3, "{:?}", paused.events);
    assert!(script.requests().len() <= 5, "{} requests", script.requests().len());
    let shown = format!("{:?}", paused.events);
    assert!(shown.contains("/model to use another model"), "{shown}");
}

#[tokio::test]
async fn one_pause_block() {
    let (paused, _) = limited_turn().await;
    assert_eq!(paused.reasons.len(), 3);
    assert!(paused.reasons.windows(2).all(|w| w[0] == w[1]), "one block is updated in place: {:?}", paused.reasons);
    let shown = format!("{:?}", paused.events);
    assert_eq!(shown.matches("/model to use another model").count(), 1, "{shown}");
}

#[tokio::test]
async fn no_reset_time() {
    let (paused, _) = limited_turn().await;
    assert_eq!(paused.waits, [20, 40, 80], "{:?}", paused.events);
}
