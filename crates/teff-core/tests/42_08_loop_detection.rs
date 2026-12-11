//! Loop detection: the same call again and again, or turns that change nothing, then a question and an action.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::loop_guard::{LoopAction, LoopGuard, LoopKind, decide};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::{Asker, Use};
use teff_provider::{ChatRequest, ToolSpec};

fn read_args(path: &str) -> Value {
    json!({ "path": path })
}

fn repeat(tool: &str, count: u32) -> LoopKind {
    LoopKind::Repeat { tool: tool.into(), count }
}

#[test]
fn same_call_three_times_is_a_repeat() {
    let mut guard = LoopGuard::new(3, 4);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), Some(repeat("read", 3)));
}

#[test]
fn argument_key_order_does_not_matter() {
    let first: Value = serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap();
    let second: Value = serde_json::from_str(r#"{"b":2,"a":1}"#).unwrap();
    let mut guard = LoopGuard::new(2, 4);
    assert_eq!(guard.observe_call("read", &first), None);
    assert_eq!(guard.observe_call("read", &second), Some(repeat("read", 2)));
}

#[test]
fn different_args_do_not_repeat() {
    let mut guard = LoopGuard::new(3, 4);
    for path in ["src/a.rs", "src/b.rs", "src/c.rs"] {
        assert_eq!(guard.observe_call("read", &read_args(path)), None, "{path}");
    }
    // The guard counts: a fourth path in the same window did not add to the first three.
    assert_eq!(guard.observe_call("read", &read_args("src/d.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/d.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/d.rs")), Some(repeat("read", 3)));
}

#[test]
fn interleaved_call_does_not_reset() {
    let mut guard = LoopGuard::new(3, 4);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/b.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), Some(repeat("read", 3)));
}

#[test]
fn four_idle_turns_is_idle() {
    let mut guard = LoopGuard::new(3, 4);
    for turn in 1..=3 {
        assert_eq!(guard.observe_turn(false, false), None, "turn {turn}");
    }
    assert_eq!(guard.observe_turn(false, false), Some(LoopKind::Idle { turns: 4 }));

    let mut guard = LoopGuard::new(3, 4);
    assert_eq!(guard.observe_turn(false, false), None);
    assert_eq!(guard.observe_turn(false, false), None);
    assert_eq!(guard.observe_turn(true, false), None, "a changed file resets the count");
    for turn in 4..=6 {
        assert_eq!(guard.observe_turn(false, false), None, "turn {turn}");
    }
    assert_eq!(guard.observe_turn(false, false), Some(LoopKind::Idle { turns: 4 }));

    let mut guard = LoopGuard::new(3, 4);
    for _ in 0..3 {
        assert_eq!(guard.observe_turn(false, false), None);
    }
    assert_eq!(guard.observe_turn(false, true), None, "a new result resets the count");
}

// ---------------------------------------------------------------------------------------
// decide: the question to the decision model, asked from inside a turn.

/// Calls `decide` once per kind from inside a turn and keeps the answers.
struct Decide {
    kinds: Vec<LoopKind>,
    step: String,
    out: Arc<Mutex<Vec<LoopAction>>>,
}

impl Pipeline for Decide {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            for kind in &self.kinds {
                let action = decide(t, kind, &self.step).await;
                self.out.lock().unwrap().push(action);
            }
            Ok(())
        })
    }
}

fn unsure() -> teff_gate::protocol::Answer {
    kit::unsure()
}

type Seen = Arc<Mutex<Vec<(Use, String)>>>;

type Reply = fn() -> teff_gate::protocol::Answer;

fn done() -> teff_gate::protocol::Answer {
    kit::noul(true)
}

fn not_done() -> teff_gate::protocol::Answer {
    kit::noul(false)
}

/// A scripted judge that answers `answer` to every question and records what it was asked.
fn judge(answer: Reply) -> (kit::Ask, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let ask: kit::Ask = Arc::new(move |use_, card, _| {
        log.lock().unwrap().push((use_, card.text.clone()));
        answer()
    });
    (ask, seen)
}

/// Runs `decide` for each kind with the judge `ask`, or with no judge at all.
async fn decided(ask: Option<kit::Ask>, kinds: Vec<LoopKind>, step: &str) -> Vec<LoopAction> {
    let env = Env::new();
    let out = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Arc::new(Decide { kinds, step: step.into(), out: out.clone() });
    let (mut front, handle) = match ask {
        Some(ask) => {
            kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true}})));
            let slot = ask.clone();
            let o = kit::open(&env.home(), &env.root, kit::Fleet::single(ScriptedProvider::new(vec![])), ask, Approvals::DenyAll, move |b| {
                b.put(Arc::new(Asker::scripted(Arc::new(move |u, c, qs| qs.iter().map(|_| slot(u, c, qs)).collect()))));
                b.pipeline(pipeline);
            });
            (o.front, o.handle)
        }
        None => {
            std::fs::create_dir_all(env.home()).unwrap();
            std::fs::write(env.home().join("config.toml"), "[local]\njudge='off'\n[plan]\nenforce=false\n").unwrap();
            engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::DenyAll, move |b| {
                b.pipeline(pipeline);
            })
        }
    };
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
    let mut kept = out.lock().unwrap();
    std::mem::take(&mut *kept)
}

#[tokio::test]
async fn done_answer_ends_turn() {
    let (ask, seen) = judge(done);
    let actions = decided(Some(ask), vec![repeat("read", 3), LoopKind::Idle { turns: 4 }], "write the parser").await;
    assert_eq!(actions, [LoopAction::EndTurn, LoopAction::EndTurn]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "one question per loop: {seen:?}");
    assert!(seen.iter().all(|(use_, card)| *use_ == Use::StepDone && card.contains("write the parser")), "{seen:?}");
}

#[tokio::test]
async fn not_done_repeat_drops_the_tool() {
    for answer in [not_done as Reply, unsure] {
        let (ask, _) = judge(answer);
        let actions = decided(Some(ask), vec![repeat("read", 3)], "write the parser").await;
        assert_eq!(actions, [LoopAction::Drop("read".into())]);
    }
}

#[tokio::test]
async fn not_done_idle_reminds() {
    for answer in [not_done as Reply, unsure] {
        let (ask, _) = judge(answer);
        let actions = decided(Some(ask), vec![LoopKind::Idle { turns: 4 }], "write the parser").await;
        let [LoopAction::Remind(text)] = actions.as_slice() else {
            panic!("expected one Remind, got {actions:?}");
        };
        assert!(text.contains("write the parser"), "the reminder names the step: {text}");
    }
}

#[tokio::test]
async fn no_asker_never_ends_the_turn() {
    let actions = decided(None, vec![repeat("read", 3), LoopKind::Idle { turns: 4 }], "write the parser").await;
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0], LoopAction::Drop("read".into()));
    assert!(matches!(&actions[1], LoopAction::Remind(text) if !text.is_empty()), "{actions:?}");
}

// ---------------------------------------------------------------------------------------
// shape_request and the reset after an action.

fn request(tools: &[&str]) -> ChatRequest {
    ChatRequest {
        tools: tools
            .iter()
            .map(|name| ToolSpec { name: (*name).into(), description: format!("{name} tool"), schema: json!({"type": "object"}) })
            .collect(),
        ..ChatRequest::default()
    }
}

fn names(req: &ChatRequest) -> Vec<&str> {
    req.tools.iter().map(|t| t.name.as_str()).collect()
}

#[test]
fn shape_request_removes_tool_once() {
    let mut guard = LoopGuard::new(3, 4);
    let mut untouched = request(&["read", "edit"]);
    guard.shape_request(&mut untouched);
    assert_eq!(names(&untouched), ["read", "edit"], "no action pending, nothing removed");

    guard.act(LoopAction::Drop("read".into()));
    let mut first = request(&["read", "edit"]);
    guard.shape_request(&mut first);
    assert_eq!(names(&first), ["edit"]);
    let mut second = request(&["read", "edit"]);
    guard.shape_request(&mut second);
    assert_eq!(names(&second), ["read", "edit"], "the tool is offered again on the next call");

    guard.act(LoopAction::Remind("finish the step".into()));
    let mut third = request(&["read", "edit"]);
    guard.shape_request(&mut third);
    assert_eq!(names(&third), ["read", "edit"], "a reminder removes nothing");
}

#[test]
fn counters_reset_after_action() {
    let mut guard = LoopGuard::new(3, 4);
    for _ in 0..2 {
        assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    }
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), Some(repeat("read", 3)));
    guard.act(LoopAction::Drop("read".into()));
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), None);
    assert_eq!(guard.observe_call("read", &read_args("src/a.rs")), Some(repeat("read", 3)), "a new window acts again");

    for _ in 0..3 {
        assert_eq!(guard.observe_turn(false, false), None);
    }
    assert_eq!(guard.observe_turn(false, false), Some(LoopKind::Idle { turns: 4 }));
    guard.act(LoopAction::Remind("finish the step".into()));
    assert_eq!(guard.observe_turn(false, false), None, "the idle count started again");
}
