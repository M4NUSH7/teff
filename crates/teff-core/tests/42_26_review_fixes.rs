//! Kernel review fixes: the learned window, agents that share a session, the idle compaction, the loop reminder, the stale lease and resume.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{Env, finish, prompt, run_turn, started};
use serde_json::json;
use teff_core::agent::{Agent, AgentSpec};
use teff_core::engine::{Compactor, DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::kernel::driver::KernelPipeline;
use teff_core::kernel::keepalive::{KeepPlan, remember, watch};
use teff_core::kernel::resume::RESUME_PROMPT;
use teff_core::kernel::types::{KernelState, PauseReason, Size};
use teff_core::kernel::window::{effective_for, learn_success_for};
use teff_core::models::Models;
use teff_core::protocol::{Event, FrontEnd, Op, Role};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, Step, text_reply, tool_reply};
use teff_core::tool::AgentInfo;
use teff_gate::ask::{Asker, Use};
use teff_provider::{ChatRequest, EventStream, Message, Part, Provider, ProviderError, StopReason, StreamEvent};
use teff_store::TeffHome;

// ---------------------------------------------------------------------------------------
// A kernel-on session whose one turn runs a job; a panic in the job is raised again in the test.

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

fn kernel_project() -> (tempfile::TempDir, teff_core::session::Prepared) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = true;
    (temp, prepared)
}

async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(script: ScriptedProvider, job: Job<P, R>, param: P) -> R {
    let (_temp, prepared) = kernel_project();
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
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

/// The reply with its reported input set, so the context use of the call is `input` over the window.
fn with_input(mut events: Vec<StreamEvent>, input: u64) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.input = input;
        }
    }
    events
}

// ---------------------------------------------------------------------------------------
// The learned window.

fn learn_job<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Vec<u64>> {
    Box::pin(async move {
        let shared = t.shared().clone();
        let key = StaticModels::key();
        let entry = StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).with_window(0).pick(Role::Orchestrator).unwrap().entry;
        [8_000, 100_000, 90_000, 120_000]
            .into_iter()
            .map(|input| {
                learn_success_for(&shared, &key, &entry, input);
                effective_for(&shared, &key, &entry)
            })
            .collect()
    })
}

#[tokio::test]
async fn small_first_success_keeps_the_assumed_window() {
    let windows = in_turn(ScriptedProvider::new(vec![]), learn_job, ()).await;
    assert_eq!(windows, [64_000, 100_000, 100_000, 120_000], "assumed until a larger success, then only raised");
}

// ---------------------------------------------------------------------------------------
// An agent at depth 1 on the session of the main agent.

const MAIN_MARK: &str = "only the main agent said this";

fn helper(t: &mut Turn<'_>) -> Agent {
    let info = AgentInfo { role: Role::Implementor, depth: 1, writes: true, mcp: Vec::new(), skills: None };
    let spec = AgentSpec { role: Role::Implementor, info, session: t.session().clone(), agent: None, write_set: None };
    let prefix = t.agent().context().prefix().clone();
    t.spawn_agent(spec, prefix)
}

struct Helped {
    stop: Result<StopReason, String>,
    holds_main: bool,
    paused: Option<PauseReason>,
}

fn helper_job<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Helped> {
    Box::pin(async move {
        // Logged under another turn number, so the helper's rows do not collide with it.
        t.agent().push_message(7, Message::user(MAIN_MARK)).unwrap();
        let (db, session) = (t.db().clone(), t.session().0.clone());
        KernelState::new(&session, Size::Small).save(&db).unwrap();
        let mut agent = helper(t);
        let (_, io) = t.split();
        let stop = agent.run("helper brief".into(), io).await.map(|o| o.stop).map_err(|e| e.to_string());
        let holds_main = agent.context().history().iter().any(|m| m.parts.iter().any(|p| matches!(p, Part::Text(s) if s == MAIN_MARK)));
        db.flush().unwrap();
        let paused = KernelState::load(&db, &session).unwrap().expect("the saved state").paused;
        Helped { stop, holds_main, paused }
    })
}

#[tokio::test]
async fn helper_agent_is_not_rebuilt_at_the_hard_threshold() {
    let call = tool_reply("", &[("c1", "echo", json!({"text": "x"}))]);
    let script = ScriptedProvider::new(vec![with_input(call, 95_000), text_reply("done")]);
    let helped = in_turn(script, helper_job, ()).await;
    assert!(helped.stop.is_ok(), "{:?}", helped.stop);
    assert!(!helped.holds_main, "the helper's history was replaced by the session log");
    assert_eq!(helped.paused, None);
}

#[tokio::test]
async fn helper_agent_overflow_stays_a_provider_error() {
    let script = ScriptedProvider::steps(vec![Step::Fail(ProviderError::ContextTooLong), Step::Respond(text_reply("unused"))]);
    let helped = in_turn(script.clone(), helper_job, ()).await;
    assert_eq!(helped.stop, Ok(StopReason::Other("error".into())));
    assert_eq!(script.requests().len(), 1, "no retry");
    assert!(!helped.holds_main, "the helper's history was replaced by the session log");
    assert_eq!(helped.paused, None, "a helper's overflow does not pause the session");
}

fn keep_job<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![]));
        let request = ChatRequest { model: "main".into(), ..ChatRequest::default() };
        remember(t.shared(), &provider, &request, Some(KeepPlan { interval: Duration::from_secs(270), max: 6 }));
        let mut agent = helper(t);
        let (_, io) = t.split();
        agent.run("helper brief".into(), io).await.unwrap();
        watch(t.shared(), t.session(), t.io().events_tx()).is_some()
    })
}

#[tokio::test]
async fn helper_agent_leaves_the_keepalive_slot_alone() {
    // The scripted model has no explicit cache, so a helper that remembered its request would empty the slot.
    let kept = in_turn(ScriptedProvider::new(vec![text_reply("done")]), keep_job, ()).await;
    assert!(kept, "the main agent's request is still remembered");
}

// ---------------------------------------------------------------------------------------
// The idle compaction.

/// Says it started, then takes two hours.
struct SlowCompactor {
    entered: Arc<tokio::sync::Notify>,
    returned: Arc<AtomicBool>,
}

impl Compactor for SlowCompactor {
    fn due(&self, _context_used: f32) -> bool {
        false
    }

    fn compact<'a>(&'a self, _t: &'a mut Turn<'_>) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            self.entered.notify_one();
            tokio::time::sleep(Duration::from_secs(7200)).await;
            self.returned.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
}

/// Reads events up to the one `stop` accepts, with no timeout (a short one would fire on paused time).
async fn read_to(front: &mut FrontEnd, stop: fn(&Event) -> bool) {
    while !stop(&front.events.recv().await.expect("the event channel closed")) {}
}

#[tokio::test(start_paused = true)]
async fn prompt_is_handled_while_the_idle_compaction_runs() {
    let (_temp, prepared) = kernel_project();
    let entered = Arc::new(tokio::sync::Notify::new());
    let returned = Arc::new(AtomicBool::new(false));
    let compactor = Arc::new(SlowCompactor { entered: entered.clone(), returned: returned.clone() });
    // 40 percent of the window: enough for the idle compaction, too little for any other.
    let script = ScriptedProvider::new(vec![with_input(text_reply("one"), 40_000), text_reply("two"), text_reply("three")]);
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(EchoTools));
            b.pipeline(Arc::new(DirectPipeline));
            b.compactor(compactor);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    read_to(&mut front, |e| matches!(e, Event::SessionStarted { .. })).await;
    prompt(&mut front, "first").await;
    read_to(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    tokio::time::timeout(Duration::from_secs(4000), entered.notified()).await.expect("the idle compaction starts");
    prompt(&mut front, "second").await;
    read_to(&mut front, |e| matches!(e, Event::TurnStarted { .. })).await;
    assert!(!returned.load(Ordering::SeqCst), "the prompt waited for the compaction to finish");
    read_to(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    front.ops.send(Op::Shutdown).await.unwrap();
    read_to(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}

// ---------------------------------------------------------------------------------------
// The loop reminder and a retried request.

/// The text a loop reminder carries.
const REMINDER_MARK: &str = "turns changed no file and brought no new tool result";

/// Rate limits the first request that holds the reminder and records which requests hold it.
#[derive(Clone)]
struct LimitedOnce {
    inner: ScriptedProvider,
    held: Arc<Mutex<Vec<bool>>>,
    limited: Arc<AtomicBool>,
}

impl Provider for LimitedOnce {
    fn id(&self) -> &str {
        "limited-once"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        let holds = kit::request_text(req).contains(REMINDER_MARK);
        self.held.lock().unwrap().push(holds);
        if holds && !self.limited.swap(true, Ordering::SeqCst) {
            return Box::pin(async { Err(ProviderError::RateLimited { reset: None }) });
        }
        self.inner.stream(req)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.inner.list_models()
    }
}

#[tokio::test]
async fn loop_reminder_survives_a_retry() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    let mut replies = Vec::new();
    for i in 1..=6 {
        std::fs::write(env.root.join(format!("src/f{i}.rs")), "fn main() {}\n").unwrap();
        replies.push(tool_reply("", &[(&format!("c{i}"), "read", json!({"path": format!("src/f{i}.rs")}))]));
    }
    replies.push(text_reply("done"));
    let provider = LimitedOnce { inner: ScriptedProvider::new(replies), held: Arc::default(), limited: Arc::default() };
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true, "loop_repeat": 50, "loop_idle_turns": 2}})));
    // The judge never says the step is done, so a loop reminds and the run goes on.
    let ask: kit::Ask = Arc::new(|use_, _, _| match use_ {
        Use::StepDone => kit::noul(false),
        Use::NeedsPlan => kit::choice(0),
        _ => kit::unsure(),
    });
    let slot = ask.clone();
    let models = Arc::new(StaticModels::new(Arc::new(provider.clone())));
    let o = kit::open(&env.home(), &env.root, models, ask, Approvals::DenyAll, move |b| {
        b.put(Arc::new(Asker::scripted(Arc::new(move |u, c, qs| qs.iter().map(|_| slot(u, c, qs)).collect()))));
        b.pipeline(Arc::new(DirectPipeline));
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let held = provider.held.lock().unwrap().clone();
    let first = held.iter().position(|h| *h).expect("a request holds the reminder");
    assert_eq!(held.get(first + 1), Some(&true), "the retry holds it too: {held:?}");
    assert_eq!(held.get(first + 2), Some(&false), "and the request after the reply does not: {held:?}");
}

// ---------------------------------------------------------------------------------------
// The stale lease.

// Pid 1 always runs and belongs to root, so a user who may not signal it must still see it.
#[cfg(not(windows))]
#[test]
fn process_of_another_user_is_alive() {
    assert!(teff_core::kernel::lease::pid_alive(1));
}

// ---------------------------------------------------------------------------------------
// Which prompt resumes a saved run.

/// Only a resumed run keeps this; a new run starts with no checkpoint.
const OLD_CHECKPOINT: &str = "checkpoint of the earlier run";

struct Saved {
    paused: Option<PauseReason>,
    prompt: &'static str,
}

/// Saves an unfinished state, sends the prompt through the kernel pipeline and returns the checkpoint it ends with.
fn pipeline_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a Saved) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move {
        let (db, session) = (t.db().clone(), t.session().0.clone());
        let mut state = KernelState::new(&session, Size::Small);
        state.last_checkpoint = Some(OLD_CHECKPOINT.into());
        state.paused = case.paused;
        state.save(&db).unwrap();
        KernelPipeline.turn(&mut *t, case.prompt.to_string()).await.unwrap();
        db.flush().unwrap();
        KernelState::load(&db, &session).unwrap().expect("the saved state").last_checkpoint
    })
}

async fn checkpoint_after(paused: Option<PauseReason>, prompt: &'static str) -> Option<String> {
    let script = ScriptedProvider::new((0..4).map(|_| text_reply("all done")).collect());
    in_turn(script, pipeline_job, Saved { paused, prompt }).await
}

#[tokio::test]
async fn new_prompt_does_not_resume_an_unpaused_run() {
    assert_eq!(checkpoint_after(None, "something unrelated").await, None);
}

#[tokio::test]
async fn paused_run_and_resume_prompt_are_resumed() {
    let old = Some(OLD_CHECKPOINT.to_string());
    assert_eq!(checkpoint_after(Some(PauseReason::Failure), "try again").await, old, "paused");
    assert_eq!(checkpoint_after(None, RESUME_PROMPT).await, old, "`--resume` after the pause was cleared");
}
