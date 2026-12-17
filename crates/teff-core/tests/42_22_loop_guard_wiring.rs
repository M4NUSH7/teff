//! In kernel mode the loop guard changes what the agent does, and `Agent::probe` refuses while paused.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, read_session, run_turn, started};
use serde_json::{Value, json};
use teff_core::agent::AgentOutcome;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::loop_guard::{BatchCall, LoopStep, after_batch};
use teff_core::protocol::{CallId, Event};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_gate::ask::{Asker, Use};
use teff_provider::{ChatRequest, Part, StopReason, StreamEvent};

/// The text a loop reminder carries, from `reminder` in `kernel/loop_guard.rs`.
const REMINDER_MARK: &str = "turns changed no file and brought no new tool result";

// ---------------------------------------------------------------------------------------
// A job run from inside a turn of a kernel-mode session whose only tool besides `echo` is `read`.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<R>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = (self.job)(t, &self.param).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

/// How the scripted judge answers the "is this step done" question.
#[derive(Clone, Copy)]
enum Judge {
    Yes,
    No,
    Unsure,
}

/// The judge as an `Ask`, and how many times it was asked the step question.
fn judge(answer: Judge) -> (kit::Ask, Arc<Mutex<u32>>) {
    let asked = Arc::new(Mutex::new(0u32));
    let count = asked.clone();
    let ask: kit::Ask = Arc::new(move |use_, _card, _questions| match use_ {
        Use::StepDone => {
            *count.lock().unwrap() += 1;
            match answer {
                Judge::Yes => kit::noul(true),
                Judge::No => kit::noul(false),
                Judge::Unsure => kit::unsure(),
            }
        }
        Use::NeedsPlan => kit::choice(0),
        _ => kit::unsure(),
    });
    (ask, asked)
}

/// Runs `job` in one turn of a session with `workflow`, `script` as its model and `ask` as its judge.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(
    workflow: Value,
    script: ScriptedProvider,
    ask: kit::Ask,
    job: Job<P, R>,
    param: P,
) -> (R, Vec<Event>) {
    let env = Env::new();
    // The built-in read tool reads these, so a repeated read succeeds and only the loop guard can stop it.
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    for f in ["a".to_string(), "b".to_string()].into_iter().chain((1..=32).map(|i| format!("f{i}"))) {
        std::fs::write(env.root.join(format!("src/{f}.rs")), "fn main() {}\n").unwrap();
    }
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let slot = ask.clone();
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), ask, Approvals::DenyAll, move |b| {
        b.put(Arc::new(Asker::scripted(Arc::new(move |u, c, qs| qs.iter().map(|_| slot(u, c, qs)).collect()))));
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take().expect("the job ran");
    (result, events)
}

fn kernel(enabled: bool, repeat: u32, idle_turns: u32) -> Value {
    json!({"kernel": {"enabled": enabled, "loop_repeat": repeat, "loop_idle_turns": idle_turns}})
}

fn read_call(n: usize, path: &str) -> Vec<StreamEvent> {
    tool_reply("", &[(&format!("c{n}"), "read", json!({"path": path}))])
}

/// `n` replies that each call `read` with the same arguments, then a closing text reply.
fn repeat_script(n: usize) -> ScriptedProvider {
    let mut replies: Vec<Vec<StreamEvent>> = (1..=n).map(|i| read_call(i, "src/a.rs")).collect();
    replies.push(text_reply("done"));
    ScriptedProvider::new(replies)
}

/// `n` replies that each call `read` with other arguments, then a closing text reply.
fn distinct_script(n: usize) -> ScriptedProvider {
    let mut replies: Vec<Vec<StreamEvent>> = (1..=n).map(|i| read_call(i, &format!("src/f{i}.rs"))).collect();
    replies.push(text_reply("done"));
    ScriptedProvider::new(replies)
}

/// The texts of the `loop` status notes, in order.
fn loop_notes(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatusNote { key, text } if key == "loop" => Some(text.clone()),
            _ => None,
        })
        .collect()
}

struct Ran {
    outcome: Result<AgentOutcome, String>,
    loop_facts: i64,
}

/// Runs the agent on "go" and counts the `loop` turn facts.
fn run_agent<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Ran> {
    Box::pin(async move {
        let outcome = {
            let (agent, io) = t.split();
            agent.run("go".into(), io).await.map_err(|e| e.to_string())
        };
        t.db().flush().unwrap();
        let loop_facts = t
            .db()
            .read(|c| Ok(c.query_row("SELECT count(*) FROM turn_facts WHERE json_extract(detail, '$.loop') IS NOT NULL", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        Ran { outcome, loop_facts }
    })
}

fn has_read(req: &ChatRequest) -> bool {
    kit::has_tool(req, "read")
}

// ---------------------------------------------------------------------------------------
// The loop: what a batch does to the run.

// default taken: the table says "no asker", but only a yes ends a turn (spec 08 rule 6), so the judge answers yes.
#[tokio::test]
async fn repeat_reads_end_the_turn() {
    let script = repeat_script(8);
    let (ask, asked) = judge(Judge::Yes);
    let (ran, events) = in_turn(kernel(true, 3, 4), script.clone(), ask, run_agent, ()).await;
    let outcome = ran.outcome.expect("the run returns an outcome");
    assert_eq!(outcome.stop, StopReason::Other("loop".into()), "{outcome:?}");
    assert_eq!(outcome.model_calls, 3, "stopped at the third identical call, long before the cap");
    assert!(outcome.text.contains("stopped:"), "the line is appended to the outcome: {}", outcome.text);
    assert_eq!(script.requests().len(), 3);
    assert_eq!(*asked.lock().unwrap(), 1, "one question for the one loop");
    assert_eq!(loop_notes(&events).len(), 1, "{events:?}");
    assert_eq!(ran.loop_facts, 1);
    assert!(kit::errors(&events).is_empty(), "{events:?}");
}

struct Steps(Vec<(Vec<(String, Value)>, bool)>);

/// Feeds each batch (calls, new_result) to `after_batch` as calls and results (a new one, or none) and keeps the steps.
fn batches<'a, 'b>(t: &'a mut Turn<'b>, input: &'a Steps) -> BoxFuture<'a, Vec<LoopStep>> {
    Box::pin(async move {
        let turn = t.number();
        let (agent, io) = t.split();
        let mut out = Vec::new();
        for (n, (calls, new_result)) in input.0.iter().enumerate() {
            let results = if *new_result {
                vec![Part::ToolResult { id: format!("call-{n}"), content: format!("output {n}"), is_error: false }]
            } else {
                Vec::new()
            };
            let calls: Vec<BatchCall> = calls.iter().enumerate().map(|(i, (tool, args))| BatchCall { id: CallId(format!("call-{n}-{i}")), tool: tool.clone(), args: args.clone() }).collect();
            out.push(after_batch(agent, io, turn, &calls, &results).await);
        }
        out
    })
}

fn read_batch(path: &str, new_result: bool) -> (Vec<(String, Value)>, bool) {
    (vec![("read".to_string(), json!({"path": path}))], new_result)
}

#[tokio::test]
async fn idle_turns_end_or_remind() {
    let two_idle = || Steps(vec![read_batch("src/a.rs", false), read_batch("src/b.rs", false)]);
    // The judge does not say the step is done: the second idle batch reminds.
    for answer in [Judge::No, Judge::Unsure] {
        let (ask, _) = judge(answer);
        let (steps, events) = in_turn(kernel(true, 3, 2), ScriptedProvider::new(vec![]), ask, batches, two_idle()).await;
        assert_eq!(steps[0], LoopStep::Continue, "one idle turn is not a loop");
        let LoopStep::Remind(text) = &steps[1] else {
            panic!("expected a Remind after two idle turns, got {steps:?}");
        };
        assert!(text.contains(REMINDER_MARK) && text.contains("2 turns"), "{text}");
        assert_eq!(loop_notes(&events).len(), 1, "{events:?}");
    }
    // The judge says it is done: the turn ends with the note as its line.
    let (ask, asked) = judge(Judge::Yes);
    let (steps, events) = in_turn(kernel(true, 3, 2), ScriptedProvider::new(vec![]), ask, batches, two_idle()).await;
    assert_eq!(steps[0], LoopStep::Continue);
    let notes = loop_notes(&events);
    assert_eq!(notes.len(), 1, "{events:?}");
    assert_eq!(steps[1], LoopStep::EndTurn(format!("stopped: {}", notes[0])));
    assert_eq!(*asked.lock().unwrap(), 1);
}

// Needs the guard to judge novelty from the batch results: with every batch bringing a result, idle never fires.
#[tokio::test]
async fn remind_text_reaches_next_request_once() {
    let script = distinct_script(6);
    let (ask, _) = judge(Judge::No);
    let (ran, events) = in_turn(kernel(true, 50, 2), script.clone(), ask, run_agent, ()).await;
    assert!(ran.outcome.is_ok(), "{:?}", ran.outcome);
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    assert!(!loop_notes(&events).is_empty(), "two idle turns are a loop: {events:?}");
    let requests = script.requests();
    let holds: Vec<bool> = requests.iter().map(|r| kit::request_text(r).contains(REMINDER_MARK)).collect();
    assert!(holds.iter().any(|h| *h), "a request after the loop holds the reminder: {holds:?}");
    assert!(!holds[0], "the first request has no reminder");
    assert!(holds.windows(2).all(|pair| !(pair[0] && pair[1])), "the reminder is for one request only: {holds:?}");
}

#[tokio::test]
async fn drop_removes_tool_from_next_request() {
    let script = repeat_script(5);
    let (ask, _) = judge(Judge::Unsure);
    let (ran, events) = in_turn(kernel(true, 3, 4), script.clone(), ask, run_agent, ()).await;
    assert!(ran.outcome.is_ok(), "{:?}", ran.outcome);
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    let requests = script.requests();
    assert!(requests.len() >= 5, "the run goes on after a drop: {}", requests.len());
    assert!(requests[..3].iter().all(has_read), "the tool is offered while the loop builds up");
    assert!(!has_read(&requests[3]), "the request after the third identical call has no read");
    assert!(has_read(&requests[4]), "the tool is back one request later");
    assert_eq!(loop_notes(&events).len(), 1, "{events:?}");
}

#[tokio::test]
async fn judge_yes_ends_turn() {
    // One batch trips both kinds: three identical calls, and an idle turn at a limit of one.
    let batch = (vec![("read".to_string(), json!({"path": "src/a.rs"})); 3], false);
    let (ask, asked) = judge(Judge::Yes);
    let (steps, events) = in_turn(kernel(true, 3, 1), ScriptedProvider::new(vec![]), ask, batches, Steps(vec![batch])).await;
    let notes = loop_notes(&events);
    assert_eq!(notes.len(), 1, "the first kind decides and only it is asked: {events:?}");
    assert!(notes[0].contains("read repeated 3 times"), "{notes:?}");
    assert_eq!(steps, [LoopStep::EndTurn(format!("stopped: {}", notes[0]))]);
    assert_eq!(*asked.lock().unwrap(), 1);

    // Through the loop: the same judge ends a real run after the first loop.
    let script = repeat_script(8);
    let (ask, _) = judge(Judge::Yes);
    let (ran, _) = in_turn(kernel(true, 3, 4), script.clone(), ask, run_agent, ()).await;
    assert_eq!(ran.outcome.expect("outcome").stop, StopReason::Other("loop".into()));
    assert_eq!(script.requests().len(), 3);
}

/// Event kinds of a run, with the tool calls in order; what must not differ between two flag-off runs.
fn shape(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ToolStarted { tool, .. } => Some(format!("tool {tool}")),
            Event::Error { message } => Some(format!("error {message}")),
            Event::StatusNote { key, .. } if key == "loop" => Some("loop".to_string()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn kernel_off_changes_nothing() {
    let (ask, asked) = judge(Judge::Yes);
    let script = repeat_script(6);
    let (ran, events) = in_turn(kernel(false, 3, 2), script.clone(), ask, run_agent, ()).await;
    let outcome = ran.outcome.expect("outcome");
    assert_eq!(outcome.stop, StopReason::EndTurn, "the run ends with the closing reply, not with a loop stop");
    assert_eq!(outcome.model_calls, 7, "every scripted reply was used");
    assert!(script.requests().iter().all(has_read), "no request loses a tool");
    assert!(loop_notes(&events).is_empty() && ran.loop_facts == 0, "no loop note or fact: {events:?}");
    assert_eq!(*asked.lock().unwrap(), 0, "the judge is not asked");
    assert!(kit::errors(&events).is_empty(), "{events:?}");

    // A run with no kernel key at all is the baseline: the same events and the same outcome.
    let (ask, _) = judge(Judge::Yes);
    let baseline_script = repeat_script(6);
    let (base, base_events) = in_turn(json!({}), baseline_script.clone(), ask, run_agent, ()).await;
    let base = base.outcome.expect("outcome");
    assert_eq!((base.stop.clone(), base.model_calls, base.tool_calls), (outcome.stop.clone(), outcome.model_calls, outcome.tool_calls));
    assert_eq!(shape(&base_events), shape(&events));
    assert_eq!(baseline_script.requests().len(), script.requests().len());

    // The wiring call is neutral on its own too.
    let repeated = (vec![("read".to_string(), json!({"path": "src/a.rs"})); 5], false);
    let (ask, asked) = judge(Judge::Yes);
    let (steps, events) = in_turn(kernel(false, 3, 1), ScriptedProvider::new(vec![]), ask, batches, Steps(vec![repeated.clone(), repeated])).await;
    assert_eq!(steps, [LoopStep::Continue, LoopStep::Continue]);
    assert!(loop_notes(&events).is_empty(), "{events:?}");
    assert_eq!(*asked.lock().unwrap(), 0);
}

// ---------------------------------------------------------------------------------------
// `Agent::probe` and the pause.

struct Probed {
    result: Result<String, String>,
    rows_before: usize,
    rows_after: usize,
}

/// A paused budget ledger for the session, then one `probe`.
fn probe_job<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Probed> {
    Box::pin(async move {
        let session = t.session().0.clone();
        t.db()
            .write(move |tx| {
                for (kind, at) in [("limit", 1_i64), ("pause", 2)] {
                    tx.execute(
                        "INSERT INTO budget_ledger (id,session_id,kind,amount_usd,spent_usd,created_at) VALUES (lower(hex(randomblob(16))),?1,?2,1.0,1.5,?3)",
                        (&session, kind, at),
                    )?;
                }
                Ok(())
            })
            .unwrap();
        t.db().flush().unwrap();
        let rows_before = read_session(t.db(), t.session()).len();
        let result = {
            let (agent, io) = t.split();
            agent.probe("are you there", io).await.map_err(|e| e.to_string())
        };
        t.db().flush().unwrap();
        let rows_after = read_session(t.db(), t.session()).len();
        Probed { result, rows_before, rows_after }
    })
}

// default taken: the ledger is a `pause` row with no `budget.session_usd`, so only `probe_guard` can refuse.
#[tokio::test]
async fn probe_refused_when_paused() {
    let script = ScriptedProvider::new(vec![text_reply("pong")]);
    let (ask, _) = judge(Judge::Unsure);
    let (probed, _) = in_turn(kernel(true, 3, 4), script.clone(), ask, probe_job, ()).await;
    let Err(text) = &probed.result else {
        panic!("probe must refuse while the ledger is paused, got {:?}", probed.result);
    };
    assert!(text.contains("paused: budget"), "{text}");
    assert!(script.requests().is_empty(), "no model call: {:?}", script.requests().len());
    assert_eq!(probed.rows_after, probed.rows_before, "no message row was added");
}

#[tokio::test]
async fn probe_runs_when_kernel_off() {
    let script = ScriptedProvider::new(vec![text_reply("pong")]);
    let (ask, _) = judge(Judge::Unsure);
    let (probed, _) = in_turn(kernel(false, 3, 4), script.clone(), ask, probe_job, ()).await;
    assert_eq!(probed.result, Ok("pong".to_string()), "the same ledger with the flag off changes nothing");
    assert_eq!(script.requests().len(), 1);
    assert!(probed.rows_after > probed.rows_before, "the probe is stored as before");
}
