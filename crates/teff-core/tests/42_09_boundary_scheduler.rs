//! The boundary scheduler: compaction is scheduled at the soft threshold and rewrites context only at a checkpoint, a model change or the hard threshold.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use serde_json::json;
use teff_core::context::RequestParams;
use teff_core::engine::{Compactor, DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::kernel::boundary::{BoundaryAction, BoundaryCx, BoundaryInput, BoundaryOutcome, apply, decide};
use teff_core::kernel::types::PauseReason;
use teff_core::lifecycle::{Cut, Lifecycle, rebuild_history};
use teff_core::protocol::{Event, FrontEnd};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::sha::sha256_hex;
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_provider::{Message, Part, Role as MsgRole, StreamEvent};
use teff_store::TeffHome;

// ---------------------------------------------------------------------------------------
// `decide`: a pure function of the input.

fn input(used: f32) -> BoundaryInput {
    BoundaryInput { used, compact_at: 0.60, compact_hard: 0.90, at_checkpoint: false, model_changed: false, scheduled: false }
}

#[test]
fn below_soft_does_nothing() {
    assert_eq!(decide(&input(0.5)), BoundaryAction::Nothing);
}

#[test]
fn soft_schedules_once() {
    assert_eq!(decide(&input(0.65)), BoundaryAction::Schedule);
    let scheduled = BoundaryInput { scheduled: true, ..input(0.65) };
    assert_eq!(decide(&scheduled), BoundaryAction::Nothing, "scheduled and no boundary waits");
}

#[test]
fn scheduled_compacts_at_checkpoint() {
    let at = BoundaryInput { scheduled: true, at_checkpoint: true, ..input(0.65) };
    assert_eq!(decide(&at), BoundaryAction::CompactNow(Cut::soft()));
}

#[test]
fn scheduled_compacts_at_model_change() {
    let at = BoundaryInput { scheduled: true, model_changed: true, ..input(0.65) };
    assert_eq!(decide(&at), BoundaryAction::CompactNow(Cut::soft()));
}

#[test]
fn hard_threshold_compacts_at_once() {
    assert_eq!(decide(&input(0.91)), BoundaryAction::CompactNow(Cut::hard()));
}

#[test]
fn model_change_alone_does_nothing() {
    let changed = BoundaryInput { model_changed: true, ..input(0.2) };
    assert_eq!(decide(&changed), BoundaryAction::Nothing);
}

// ---------------------------------------------------------------------------------------
// From inside a turn of a kernel-on session: a live agent over a logged conversation.

fn filler(n: usize) -> String {
    "lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(n / 50 + 2).chars().take(n).collect()
}

fn turn_messages(turn: i64, result_text: &str) -> Vec<Message> {
    let id = format!("c{turn}");
    vec![
        Message { role: MsgRole::User, parts: vec![Part::Text(format!("question {turn}"))] },
        Message {
            role: MsgRole::Assistant,
            parts: vec![
                Part::Text(format!("looking at turn {turn}")),
                Part::ToolCall { id: id.clone(), name: "read".into(), args: json!({ "path": "src/a.rs" }) },
            ],
        },
        Message { role: MsgRole::Tool, parts: vec![Part::ToolResult { id, content: result_text.into(), is_error: false }] },
        Message { role: MsgRole::Assistant, parts: vec![Part::Text(format!("answer {turn}"))] },
    ]
}

/// Pushes `turns` turns through the live agent, so the log and the live history agree.
fn push_conversation(t: &mut Turn<'_>, turns: i64, size: usize) {
    for turn in 1..=turns {
        for m in turn_messages(turn, &format!("fn t{turn}()\n{}", filler(size))) {
            t.agent().push_message(turn as u32, m).unwrap();
        }
    }
}

struct Case {
    turns: i64,
    size: usize,
    /// Characters of one more user message, to push the recent turn past the window.
    last_user_chars: usize,
}

struct Applied {
    outcome: BoundaryOutcome,
    before: Vec<Message>,
    after: Vec<Message>,
    expected_soft: Result<Vec<Message>, String>,
    prefix_before: String,
    prefix_after: String,
}

fn prefix_hash(t: &mut Turn<'_>) -> String {
    let req = t.agent().context().request(&RequestParams { model: "scripted-1".into(), ..Default::default() });
    sha256_hex(format!("{:?}|{:?}", req.system, req.tools).as_bytes())
}

/// Logs the conversation, schedules a compaction and applies the boundary at a checkpoint.
fn apply_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a Case) -> BoxFuture<'a, Applied> {
    Box::pin(async move {
        push_conversation(t, case.turns, case.size);
        if case.last_user_chars > 0 {
            let turn = case.turns as u32 + 1;
            t.agent().push_message(turn, Message::user(filler(case.last_user_chars))).unwrap();
        }
        let before = t.agent().context().history().to_vec();
        let prefix_before = prefix_hash(t);
        let expected_soft = rebuild_history(t.db(), t.session(), &Cut::soft());
        t.agent().set_boundary_scheduled(true);
        let turn = t.number();
        let outcome = {
            let (agent, io) = t.split();
            apply(BoundaryCx { agent, io, turn, at_checkpoint: true, model_changed: false }).await
        };
        let after = t.agent().context().history().to_vec();
        let prefix_after = prefix_hash(t);
        Applied { outcome, before, after, expected_soft, prefix_before, prefix_after }
    })
}

type Caught<R> = std::thread::Result<R>;

struct Run<P, R> {
    job: for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>,
    param: P,
    out: Arc<Mutex<Option<Caught<R>>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let caught = AssertUnwindSafe((self.job)(t, &self.param)).catch_unwind().await;
            *self.out.lock().unwrap() = Some(caught);
            Ok(())
        })
    }
}

fn kernel_project() -> (tempfile::TempDir, teff_core::session::Prepared) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = true;
    (temp, prepared)
}

/// Runs `job` in one turn of a kernel-on session over a model with `window` tokens; a panic in it is raised again here.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(
    window: u64,
    job: for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>,
    param: P,
) -> R {
    let (_temp, prepared) = kernel_project();
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).with_window(window)));
            b.tools(Arc::new(EchoTools));
            b.pipeline(pipeline);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    match out.lock().unwrap().take().expect("the job ran") {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[tokio::test]
async fn apply_leaves_prefix_unchanged() {
    let done = in_turn(100_000, apply_job, Case { turns: 10, size: 5000, last_user_chars: 0 }).await;
    assert_eq!(done.outcome, BoundaryOutcome::Compacted, "the scheduled cut runs at a checkpoint");
    assert_ne!(done.before, done.after, "the history was rewritten");
    assert_eq!(done.prefix_before, done.prefix_after, "blocks 1 to 5 hash the same before and after");
}

#[tokio::test]
async fn apply_rewrites_history_from_the_log() {
    let done = in_turn(100_000, apply_job, Case { turns: 10, size: 5000, last_user_chars: 0 }).await;
    assert_eq!(done.outcome, BoundaryOutcome::Compacted);
    assert_eq!(Ok(done.after), done.expected_soft, "the history equals rebuild_history for the same cut");
}

#[tokio::test]
async fn cannot_fit_becomes_pause() {
    let done = in_turn(20_000, apply_job, Case { turns: 3, size: 500, last_user_chars: 200_000 }).await;
    assert_eq!(done.outcome, BoundaryOutcome::Pause(PauseReason::ContextTooLong));
    assert_eq!(done.before, done.after, "a pause leaves the history as it was");
}

// ---------------------------------------------------------------------------------------
// The turn-end check and a scripted run.

/// The events that arrive within `wait` of now.
async fn drain(front: &mut FrontEnd, wait: Duration) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(wait, front.events.recv()).await {
        out.push(event);
    }
    out
}

fn compacted(events: &[Event]) -> usize {
    events.iter().filter(|e| matches!(e, Event::Status { verb, .. } if verb == "compacted")).count()
}

/// The reply with its reported input set, so the context use of the call is `input` over the window.
fn with_input(mut events: Vec<StreamEvent>, input: u64) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.input = input;
        }
    }
    events
}

/// Opens a kernel-on session over `script` (window 100 000) that runs the agent directly; returns the events of one turn and what follows it.
async fn scripted(script: ScriptedProvider) -> (Vec<Event>, Vec<Event>) {
    let (_temp, prepared) = kernel_project();
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(EchoTools));
            b.pipeline(Arc::new(DirectPipeline));
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    let turn = run_turn(&mut front, "go").await;
    let after = drain(&mut front, Duration::from_millis(1500)).await;
    finish(front, handle).await;
    (turn, after)
}

#[tokio::test]
async fn kernel_mode_turn_end_does_not_compact_again() {
    assert!(Lifecycle::new(0.6).due(0.95), "with the flag false the turn-end check is as before");
    let script = ScriptedProvider::new(vec![with_input(text_reply("done"), 95_000)]);
    let (turn, after) = scripted(script).await;
    let errors: Vec<&Event> = turn.iter().chain(&after).filter(|e| matches!(e, Event::Error { .. })).collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(compacted(&turn) + compacted(&after), 0, "the reply used 95 percent, and kernel mode leaves the turn end alone");
}

#[tokio::test]
async fn scripted_run_compacts_mid_turn() {
    let echo = |n: usize, input: u64| with_input(tool_reply("", &[(&format!("c{n}"), "echo", json!({ "text": "x" }))]), input);
    let script = ScriptedProvider::new(vec![
        echo(1, 20_000),
        echo(2, 20_000),
        echo(3, 20_000),
        echo(4, 92_000),
        echo(5, 20_000),
        echo(6, 20_000),
        with_input(text_reply("all done"), 92_000),
    ]);
    let (turn, after) = scripted(script.clone()).await;
    assert_eq!(compacted(&turn), 1, "one compaction in the turn: {turn:?}");
    assert_eq!(compacted(&after), 0, "none at the turn end");
    let finished_before = turn
        .iter()
        .take_while(|e| !matches!(e, Event::Status { verb, .. } if verb == "compacted"))
        .filter(|e| matches!(e, Event::ToolFinished { .. }))
        .count();
    assert_eq!(finished_before, 4, "after the fourth batch and before the fifth");
    assert_eq!(script.requests().len(), 7);
}
