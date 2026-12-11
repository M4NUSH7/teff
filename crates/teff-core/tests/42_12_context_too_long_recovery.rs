//! Recovery from a context-too-long reply: one rebuild from the log with a harder cut and a retry, then a pause.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use serde_json::json;
use teff_core::agent::AgentOutcome;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::recover::{Recover, RecoverCx, Recovery};
use teff_core::kernel::types::{KernelState, PauseReason, Size};
use teff_core::kernel::window::effective_for;
use teff_core::lifecycle::{Cut, rebuild_history};
use teff_core::models::Models;
use teff_core::protocol::{Event, Role};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, Step, text_reply};
use teff_provider::{Message, Part, ProviderError, Role as MsgRole, StopReason};
use teff_store::TeffHome;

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

fn push_conversation(t: &mut Turn<'_>, turns: i64, size: usize) {
    for turn in 1..=turns {
        for m in turn_messages(turn, &format!("fn t{turn}()\n{}", filler(size))) {
            t.agent().push_message(turn as u32, m).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------------------
// A session whose one turn runs a job; a panic in the job is raised again in the test.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<std::thread::Result<R>>>>,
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

async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(
    kernel: bool,
    window: u64,
    script: ScriptedProvider,
    job: Job<P, R>,
    param: P,
) -> (R, Vec<Event>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = kernel;
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script)).with_window(window)));
            b.tools(Arc::new(EchoTools));
            b.pipeline(pipeline);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    match out.lock().unwrap().take().expect("the job ran") {
        Ok(result) => (result, events),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn paused_events(events: &[Event]) -> Vec<(String, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Paused { reason, until } => Some((reason.clone(), until.clone())),
            _ => None,
        })
        .collect()
}

fn errors(events: &[Event]) -> Vec<&Event> {
    events.iter().filter(|e| matches!(e, Event::Error { .. })).collect()
}

// ---------------------------------------------------------------------------------------
// `Recover` called directly over a logged conversation.

#[derive(Clone, Copy)]
enum Call {
    Overflow,
    Success,
}

struct Case {
    turns: i64,
    size: usize,
    /// Characters of one more user message, to push the recent turn past the window.
    last_user_chars: usize,
    calls: Vec<Call>,
    save_state: bool,
    /// The token estimate of the request that overflowed.
    sent_tokens: u64,
}

impl Case {
    fn new(calls: Vec<Call>) -> Case {
        Case { turns: 10, size: 5000, last_user_chars: 0, calls, save_state: false, sent_tokens: 100_000 }
    }
}

struct Recovered {
    recoveries: Vec<Recovery>,
    /// The history after each call.
    histories: Vec<Vec<Message>>,
    before: Vec<Message>,
    expected_hard: Result<Vec<Message>, String>,
    learned: u64,
    state: Option<KernelState>,
}

fn recover_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a Case) -> BoxFuture<'a, Recovered> {
    Box::pin(async move {
        push_conversation(t, case.turns, case.size);
        if case.last_user_chars > 0 {
            t.agent().push_message(case.turns as u32 + 1, Message::user(filler(case.last_user_chars))).unwrap();
        }
        let (shared, session, turn, db) = (t.shared().clone(), t.session().clone(), t.number(), t.db().clone());
        if case.save_state {
            KernelState::new(&session.0, Size::Small).save(&db).unwrap();
        }
        let before = t.agent().context().history().to_vec();
        let expected_hard = rebuild_history(&db, &session, &Cut::hard());
        let key = StaticModels::key();
        let mut recover = Recover::default();
        let (mut recoveries, mut histories) = (Vec::new(), Vec::new());
        for call in &case.calls {
            let (agent, io) = t.split();
            match call {
                Call::Overflow => {
                    let cx = RecoverCx { shared: &shared, context: agent.context_mut(), session: &session, io, turn, key: &key, sent_tokens: case.sent_tokens };
                    recoveries.push(recover.on_overflow(cx).await);
                }
                Call::Success => recover.on_success(),
            }
            histories.push(agent.context().history().to_vec());
        }
        let unknown = StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).with_window(0).pick(Role::Orchestrator).unwrap().entry;
        let learned = effective_for(&shared, &key, &unknown);
        db.flush().unwrap();
        let state = KernelState::load(&db, &session.0).unwrap();
        Recovered { recoveries, histories, before, expected_hard, learned, state }
    })
}

async fn recovered(case: Case) -> (Recovered, Vec<Event>) {
    in_turn(true, 100_000, ScriptedProvider::new(vec![]), recover_job, case).await
}

#[tokio::test]
async fn first_overflow_rebuilds_and_retries() {
    let (done, _) = recovered(Case::new(vec![Call::Overflow])).await;
    assert_eq!(done.recoveries, [Recovery::Retry]);
    assert_ne!(done.histories[0], done.before, "the history was rebuilt");
    assert_eq!(Ok(done.histories[0].clone()), done.expected_hard, "it equals rebuild_history with the hard cut");
}

#[tokio::test]
async fn second_overflow_pauses() {
    let (done, _) = recovered(Case::new(vec![Call::Overflow, Call::Overflow])).await;
    assert_eq!(done.recoveries, [Recovery::Retry, Recovery::Pause]);
    assert_eq!(done.histories[1], done.histories[0], "the second overflow rebuilds nothing");
}

#[tokio::test]
async fn success_resets_the_count() {
    let (done, _) = recovered(Case::new(vec![Call::Overflow, Call::Success, Call::Overflow])).await;
    assert_eq!(done.recoveries, [Recovery::Retry, Recovery::Retry]);
}

#[tokio::test]
async fn overflow_teaches_the_window() {
    let (done, _) = recovered(Case::new(vec![Call::Overflow])).await;
    assert_eq!(done.learned, 90_000, "the window store holds 90 percent of the 100000 tokens sent");
}

#[tokio::test]
async fn pause_marks_state_and_emits_event() {
    let mut case = Case::new(vec![Call::Overflow, Call::Overflow]);
    case.save_state = true;
    let (done, events) = recovered(case).await;
    assert_eq!(done.recoveries, [Recovery::Retry, Recovery::Pause]);
    assert_eq!(done.state.expect("the saved state").paused, Some(PauseReason::ContextTooLong));
    assert_eq!(paused_events(&events), [("context too long after one recovery".to_string(), None)]);
}

#[tokio::test]
async fn cannot_fit_pauses_at_once() {
    let mut case = Case::new(vec![Call::Overflow]);
    case.turns = 3;
    case.size = 500;
    case.last_user_chars = 400_000;
    let (done, _) = in_turn(true, 20_000, ScriptedProvider::new(vec![]), recover_job, case).await;
    assert_eq!(done.recoveries, [Recovery::Pause], "the harder cut cannot fit either");
    assert_eq!(done.histories[0], done.before, "nothing was rebuilt");
}

// ---------------------------------------------------------------------------------------
// The call site in `call_model`, with a scripted provider.

struct Ran {
    outcome: Result<AgentOutcome, String>,
    codes: Vec<String>,
}

/// Saves a kernel state, runs the agent once and reads the error codes written.
fn run_agent<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Ran> {
    Box::pin(async move {
        let db = t.db().clone();
        KernelState::new(&t.session().0, Size::Small).save(&db).unwrap();
        let (agent, io) = t.split();
        let outcome = agent.run("go".into(), io).await.map_err(|e| e.to_string());
        db.flush().unwrap();
        let codes = db
            .read(|c| {
                Ok(c.prepare("SELECT code FROM errors WHERE code IS NOT NULL ORDER BY rowid")?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap();
        Ran { outcome, codes }
    })
}

fn recovering(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, Event::Status { verb, target, .. } if verb == "recovering" && target == "context too long"))
        .count()
}

#[tokio::test]
async fn scripted_provider_overflow_then_ok() {
    let script = ScriptedProvider::steps(vec![Step::Fail(ProviderError::ContextTooLong), Step::Respond(text_reply("recovered"))]);
    let (ran, events) = in_turn(true, 100_000, script.clone(), run_agent, ()).await;
    let outcome = ran.outcome.expect("the run returns an outcome");
    assert_eq!(outcome.text, "recovered", "{outcome:?}");
    assert_eq!(recovering(&events), 1, "{events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(script.requests().len(), 2);
}

#[tokio::test]
async fn scripted_provider_two_overflows_pause_the_run() {
    let script = ScriptedProvider::steps(vec![Step::Fail(ProviderError::ContextTooLong), Step::Fail(ProviderError::ContextTooLong)]);
    let (ran, events) = in_turn(true, 100_000, script, run_agent, ()).await;
    let outcome = ran.outcome.expect("the run returns an outcome");
    assert_eq!(outcome.stop, StopReason::Other("paused: context_too_long".into()), "{outcome:?}");
    assert!(errors(&events).is_empty(), "no Event::Error: {events:?}");
    assert!(ran.codes.is_empty(), "no error row: {:?}", ran.codes);
}

#[tokio::test]
async fn flag_off_keeps_old_behaviour() {
    let script = ScriptedProvider::steps(vec![Step::Fail(ProviderError::ContextTooLong)]);
    let (ran, events) = in_turn(false, 100_000, script.clone(), run_agent, ()).await;
    let outcome = ran.outcome.expect("the run returns an outcome");
    assert_eq!(outcome.stop, StopReason::Other("error".into()), "{outcome:?}");
    assert_eq!(ran.codes, ["context_too_long"]);
    assert_eq!(errors(&events).len(), 1, "{events:?}");
    assert_eq!(recovering(&events), 0);
    assert_eq!(script.requests().len(), 1, "no retry");
}
