//! Keepalive pings while a wait lasts, and compaction while the user is idle.

// default taken: timed tests run on paused tokio time with the real 270 s plan; the front-end helpers here have no timeouts, which paused time would trip.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use loop_common::{Env, prompt};
use serde_json::{Value, json};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::idle::{IdleState, due};
use teff_core::kernel::keepalive::{KeepPlan, ping_request, remember, watch};
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, Step, text_reply};
use teff_provider::{
    CacheBoundary, CacheMode, CacheTtl, ChatRequest, Effort, EventStream, Message, Part, Provider, ProviderError, ToolSpec,
};
use tokio::time::Instant;

/// The ping interval of the timed tests: the real one.
const INTERVAL: Duration = Duration::from_secs(270);
/// How long a test lets time pass after a drop or a full set of pings to see whether more arrive.
const SETTLE: Duration = INTERVAL;

/// Moves paused time on by `d` in one-second steps, letting the spawned tasks run after each.
async fn elapse(d: Duration) {
    for _ in 0..d.as_secs() {
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
}

async fn next_event(front: &mut FrontEnd) -> Event {
    front.events.recv().await.expect("the event channel closed")
}

/// Events through `TurnEnded`, with no timeout (a timeout would fire on paused time).
async fn run_turn(front: &mut FrontEnd, text: &str) -> Vec<Event> {
    prompt(front, text).await;
    let mut out = Vec::new();
    loop {
        let e = next_event(front).await;
        let done = matches!(e, Event::TurnEnded { .. });
        out.push(e);
        if done {
            return out;
        }
    }
}

async fn started(front: &mut FrontEnd) {
    match next_event(front).await {
        Event::SessionStarted { .. } => {}
        other => panic!("expected SessionStarted, got {other:?}"),
    }
}

async fn finish(mut front: FrontEnd, handle: SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    while !matches!(next_event(&mut front).await, Event::SessionEnded) {}
    handle.wait().await.unwrap();
}

// ---------------------------------------------------------------------------------------
// Pure: the plan, the ping request and the idle rule.

#[test]
fn plan_only_for_explicit_five_minute() {
    for mode in [CacheMode::Explicit, CacheMode::Implicit, CacheMode::None] {
        for ttl in [CacheTtl::FiveMinutes, CacheTtl::OneHour] {
            let plan = KeepPlan::for_cache(mode, ttl);
            if mode == CacheMode::Explicit && ttl == CacheTtl::FiveMinutes {
                assert_eq!(plan, Some(KeepPlan { interval: Duration::from_secs(270), max: 6 }), "{mode:?} {ttl:?}");
            } else {
                assert_eq!(plan, None, "{mode:?} {ttl:?}");
            }
        }
    }
}

fn rich_request() -> ChatRequest {
    ChatRequest {
        model: "model-x".into(),
        system: vec![Part::Text("system text".into())],
        messages: vec![Message::user("first"), Message::user("second")],
        tools: vec![ToolSpec { name: "read".into(), description: "reads".into(), schema: json!({"type": "object"}) }],
        cache: vec![CacheBoundary::AfterTools, CacheBoundary::AfterSystem, CacheBoundary::AfterMessage(1)],
        max_output: Some(4096),
        effort: Some(Effort::High),
        parallel_tools: Some(true),
        session: Some("s1".into()),
        cache_ttl: CacheTtl::OneHour,
        ..ChatRequest::default()
    }
}

#[test]
fn ping_request_changes_only_max_output() {
    let original = rich_request();
    let ping = ping_request(&original);
    assert_eq!(ping.max_output, Some(1));
    let mut expected = original.clone();
    expected.max_output = Some(1);
    assert_eq!(ping, expected, "the prefix and every other field are the same bytes");
    assert_ne!(ping, original, "the ping is not the request itself");
    assert_eq!(original.max_output, Some(4096), "the original is not touched");
}

#[test]
fn idle_due_rules() {
    let ttl = Duration::from_secs(300);
    let secs = Duration::from_secs;
    // At and past ttl - 60 s, with enough of the window used and nothing compacted yet.
    assert!(due(true, secs(240), ttl, 0.5, 0.30, false), "ttl - 60 s is due");
    assert!(due(true, secs(241), ttl, 0.5, 0.30, false));
    assert!(due(true, secs(900), ttl, 0.5, 0.30, false));
    // Below ttl - 60 s.
    assert!(!due(true, secs(239), ttl, 0.5, 0.30, false), "one second early");
    assert!(!due(true, secs(0), ttl, 0.5, 0.30, false));
    // Below the least use.
    assert!(!due(true, secs(600), ttl, 0.29, 0.30, false), "used below min_use");
    assert!(due(true, secs(600), ttl, 0.30, 0.30, false), "used equal to min_use");
    // Already compacted in this idle period.
    assert!(!due(true, secs(600), ttl, 0.9, 0.30, true), "already");
}

/// What the idle arm does at one tick, written from the spec: a new turn starts a new idle period.
fn tick(state: &mut IdleState, turn: u32, idle_for: Duration, used: f32) -> bool {
    if state.turn != turn {
        state.turn = turn;
        state.already = false;
    }
    let compact = due(true, idle_for, Duration::from_secs(300), used, 0.30, state.already);
    if compact {
        state.already = true;
    }
    compact
}

// default taken: `on_tick` is crate-private on a fixed 30 s timer, so this drives `due` and `IdleState` tick by tick.
#[test]
fn idle_tick_compacts_once() {
    let mut state = IdleState::default();
    let mut compactions = 0;
    for idle_for in [30, 60, 120, 240, 270, 300, 330] {
        if tick(&mut state, 1, Duration::from_secs(idle_for), 0.5) {
            compactions += 1;
        }
    }
    assert_eq!(compactions, 1, "two ticks in one idle period compact once");
    assert!(state.already);
    // A user message starts a new turn and re-arms it.
    assert!(tick(&mut state, 2, Duration::from_secs(300), 0.5), "the next idle period compacts again");
    assert!(!tick(&mut state, 2, Duration::from_secs(330), 0.5));
}

// ---------------------------------------------------------------------------------------
// A job run from inside a turn of a kernel-mode session, so a `Shared` exists.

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

/// Runs `job` in one turn of a session configured with `workflow`; returns its result and the turn's events.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(workflow: Value, job: Job<P, R>, param: P) -> (R, Vec<Event>) {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", Some(workflow));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(ScriptedProvider::new(vec![])), kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take().expect("the job ran");
    (result, events)
}

fn kernel_on() -> Value {
    json!({"kernel": {"enabled": true}})
}

/// The provider the pings go through: records when each request arrived, then answers from a script.
struct Pings {
    inner: ScriptedProvider,
    arrivals: Mutex<Vec<Instant>>,
}

impl Pings {
    fn new(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Pings { inner: ScriptedProvider::steps(steps), arrivals: Mutex::new(Vec::new()) })
    }

    /// `n` plain replies.
    fn replying(n: usize) -> Arc<Self> {
        Self::new((0..n).map(|_| Step::Respond(text_reply("."))).collect())
    }

    fn count(&self) -> usize {
        self.arrivals.lock().unwrap().len()
    }

    fn arrivals_from(&self, from: usize) -> Vec<Instant> {
        self.arrivals.lock().unwrap()[from..].to_vec()
    }
}

impl Provider for Pings {
    fn id(&self) -> &str {
        "pings"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        self.arrivals.lock().unwrap().push(Instant::now());
        self.inner.stream(req)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.inner.list_models()
    }
}

fn last_request() -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: vec![Message::user("hello")],
        max_output: Some(4096),
        session: Some("s1".into()),
        ..ChatRequest::default()
    }
}

#[derive(Clone, Copy)]
enum Hold {
    /// Keep the guard for this long (paused time).
    For(Duration),
    /// Keep the guard until `n` pings arrived; with `linger`, five more intervals of paused time to see if more come.
    Until { n: usize, linger: bool },
}

struct Case {
    pings: Arc<Pings>,
    plan: KeepPlan,
    holds: Vec<Hold>,
}

/// What one wait saw.
struct Waited {
    /// `watch` returned a guard.
    guarded: bool,
    /// Pings that arrived while the guard was held.
    during: usize,
    /// When each of them arrived, from the moment `watch` was called.
    offsets: Vec<Duration>,
    /// Pings of the wait counted one settle after the drop, and four settles after that.
    after_drop: usize,
    late: usize,
}

fn wait_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a Case) -> BoxFuture<'a, Vec<Waited>> {
    Box::pin(async move {
        let provider: Arc<dyn Provider> = case.pings.clone();
        remember(t.shared(), &provider, &last_request(), Some(case.plan));
        let mut out = Vec::new();
        for hold in &case.holds {
            let before = case.pings.count();
            let began = Instant::now();
            let Some(guard) = watch(t.shared(), t.session(), t.io().events_tx()) else {
                out.push(Waited { guarded: false, during: 0, offsets: Vec::new(), after_drop: 0, late: 0 });
                continue;
            };
            match *hold {
                Hold::For(wait) => elapse(wait).await,
                Hold::Until { n, linger } => {
                    let deadline = std::time::Instant::now() + Duration::from_secs(30);
                    while case.pings.count() - before < n && std::time::Instant::now() < deadline {
                        elapse(Duration::from_secs(1)).await;
                    }
                    if linger {
                        elapse(case.plan.interval * 5).await;
                    }
                }
            }
            let during = case.pings.count() - before;
            drop(guard);
            elapse(SETTLE).await;
            let after_drop = case.pings.count() - before;
            elapse(SETTLE * 4).await;
            let late = case.pings.count() - before;
            let offsets = case.pings.arrivals_from(before).into_iter().map(|at| at.duration_since(began)).collect();
            out.push(Waited { guarded: true, during, offsets, after_drop, late });
        }
        out
    })
}

/// The texts of the `keepalive` status notes, in order.
fn notes(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatusNote { key, text } if key == "keepalive" => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn no_ping_before_interval() {
    // A wait of 200 s against the 270 s interval.
    let pings = Pings::replying(4);
    let case = Case { pings: pings.clone(), plan: KeepPlan { interval: INTERVAL, max: 6 }, holds: vec![Hold::For(Duration::from_secs(200))] };
    let (waited, events) = in_turn(kernel_on(), wait_job, case).await;
    assert!(waited[0].guarded, "watch returns a guard for a remembered 5-minute plan");
    assert_eq!(waited[0].during, 0, "no ping before the interval");
    assert_eq!(pings.count(), 0);
    assert!(notes(&events).is_empty(), "{events:?}");
}

#[tokio::test(start_paused = true)]
async fn pings_at_interval_up_to_max() {
    let pings = Pings::replying(12);
    let case = Case { pings: pings.clone(), plan: KeepPlan { interval: INTERVAL, max: 6 }, holds: vec![Hold::Until { n: 6, linger: true }] };
    let (waited, events) = in_turn(kernel_on(), wait_job, case).await;
    let wait = &waited[0];
    assert!(wait.guarded);
    assert_eq!(wait.during, 6, "exactly 6 pings, not more after a long linger");
    assert_eq!(wait.late, 6);
    for (k, offset) in wait.offsets.iter().enumerate() {
        assert!(*offset >= INTERVAL * (k as u32 + 1), "ping {} came at {offset:?}, before {} intervals", k + 1, k + 1);
    }
    let expected = ping_request(&last_request());
    let seen = pings.inner.requests();
    assert_eq!(seen.len(), 6);
    assert!(seen.iter().all(|r| *r == expected), "every ping is the last request with max_output 1");
    let want: Vec<String> = (1..=6).map(|n| format!("ping {n} of 6")).collect();
    assert_eq!(notes(&events), want);
}

#[tokio::test(start_paused = true)]
async fn dropping_guard_stops_pings() {
    let pings = Pings::replying(12);
    let case = Case { pings: pings.clone(), plan: KeepPlan { interval: INTERVAL, max: 6 }, holds: vec![Hold::Until { n: 2, linger: false }] };
    let (waited, _) = in_turn(kernel_on(), wait_job, case).await;
    let wait = &waited[0];
    assert!(wait.guarded);
    assert!(wait.during >= 2, "the pings that came before the drop");
    assert_eq!(wait.late, wait.after_drop, "no ping after the drop");
    assert!(wait.late < 6, "the wait did not run to its maximum: {}", wait.late);
}

fn watch_job<'a, 'b>(t: &'a mut Turn<'b>, remembered: &'a bool) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        if *remembered {
            let provider: Arc<dyn Provider> = Pings::replying(2);
            remember(t.shared(), &provider, &last_request(), Some(KeepPlan { interval: INTERVAL, max: 6 }));
        }
        watch(t.shared(), t.session(), t.io().events_tx()).is_some()
    })
}

#[tokio::test(start_paused = true)]
async fn watch_is_none_when_disabled() {
    let (on, _) = in_turn(kernel_on(), watch_job, true).await;
    assert!(on, "with the kernel and the keepalive on, a remembered plan gives a guard");
    let (no_keepalive, _) = in_turn(json!({"kernel": {"enabled": true, "keepalive": false}}), watch_job, true).await;
    assert!(!no_keepalive, "keepalive false");
    let (no_kernel, _) = in_turn(json!({"kernel": {"enabled": false}}), watch_job, true).await;
    assert!(!no_kernel, "kernel.enabled false");
    let (nothing, _) = in_turn(kernel_on(), watch_job, false).await;
    assert!(!nothing, "nothing remembered");
}

#[tokio::test(start_paused = true)]
async fn count_resets_per_wait() {
    let pings = Pings::replying(15);
    let case = Case {
        pings: pings.clone(),
        plan: KeepPlan { interval: INTERVAL, max: 6 },
        holds: vec![Hold::Until { n: 6, linger: true }, Hold::Until { n: 6, linger: true }],
    };
    let (waited, events) = in_turn(kernel_on(), wait_job, case).await;
    assert_eq!((waited[0].late, waited[1].late), (6, 6), "each wait sends its own 6");
    assert_eq!(pings.count(), 12);
    let notes = notes(&events);
    assert_eq!(notes.iter().filter(|text| text.as_str() == "ping 1 of 6").count(), 2, "{notes:?}");
}

#[tokio::test(start_paused = true)]
async fn failed_ping_is_a_note() {
    let steps = vec![
        Step::Respond(text_reply(".")),
        Step::Fail(ProviderError::BadRequest { message: "the ping failed".into() }),
        Step::Respond(text_reply(".")),
        Step::Respond(text_reply(".")),
    ];
    let pings = Pings::new(steps);
    let case = Case { pings: pings.clone(), plan: KeepPlan { interval: INTERVAL, max: 3 }, holds: vec![Hold::Until { n: 3, linger: true }] };
    let (waited, events) = in_turn(kernel_on(), wait_job, case).await;
    assert_eq!(waited[0].late, 3, "the wait went on past the failed ping");
    assert!(notes(&events).len() >= 3, "every ping, the failed one too, leaves a note: {:?}", notes(&events));
    assert!(kit::errors(&events).is_empty(), "a failed ping is never an error: {events:?}");
}
