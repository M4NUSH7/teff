//! Parallel read tools: read-only calls of one reply run together up to a cap, results are stored in call order, a write runs alone.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use loop_common::{CountingPolicy, Env, Tools, approve, finish, next_event, prompt, run_turn, started, until};
use serde_json::{Value, json};
use teff_core::kernel::parallel::groups;
use teff_core::permission::{Approval, PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, PermissionMode, SessionId};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_core::tool::{Action, ActionError, ActionKind, Tool, ToolCx, ToolDef, ToolOutput};
use teff_provider::{Part, Role as MsgRole};
use teff_store::{Db, TeffHome};

// ---------------------------------------------------------------------------------------
// `groups`: a pure function.

const R: bool = true;
const W: bool = false;

#[test]
fn groups_splits_runs_and_isolates_writes() {
    assert_eq!(groups(&[R, R, W, R, R, R], 8), [0..2, 2..3, 3..6]);
}

#[test]
fn groups_respects_cap() {
    assert_eq!(groups(&[R; 10], 4), [0..4, 4..8, 8..10]);
}

#[test]
fn cap_one_is_sequential() {
    let ones: Vec<_> = (0..10).map(|i| i..i + 1).collect();
    assert_eq!(groups(&[R; 10], 1), ones);
    assert_eq!(groups(&[R; 10], 0), ones);
}

/// A small seeded generator, so the inputs are the same on every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

#[test]
fn groups_cover_every_index_once() {
    let mut rng = Lcg(42);
    for case in 0..200 {
        let len = (rng.next() % 30) as usize;
        let read_only: Vec<bool> = (0..len).map(|_| !rng.next().is_multiple_of(4)).collect();
        let cap = (rng.next() % 6) as usize;
        let ranges = groups(&read_only, cap);
        let mut next = 0;
        for (i, range) in ranges.iter().enumerate() {
            assert_eq!(range.start, next, "case {case}: contiguous, {ranges:?} for {read_only:?} cap {cap}");
            assert!(range.end > range.start, "case {case}: no empty range");
            next = range.end;
            if range.len() > 1 {
                assert!(read_only[range.clone()].iter().all(|r| *r), "case {case}: only read-only calls share a range");
                assert!(range.len() <= cap, "case {case}: a range is at most cap calls");
            }
            if !read_only[range.start] {
                assert_eq!(range.len(), 1, "case {case}: a write is alone");
            }
            let joins_next = ranges.get(i + 1).is_some_and(|n| read_only[range.start] && read_only[n.start]);
            if joins_next && cap > 1 {
                assert_eq!(range.len(), cap, "case {case}: a read-only run is cut at cap, not earlier");
            }
        }
        assert_eq!(next, len, "case {case}: every index is covered");
    }
}

// ---------------------------------------------------------------------------------------
// Slow tools that record when they ran.

#[derive(Clone, Debug)]
struct Span {
    label: String,
    start: Instant,
    end: Instant,
}

type Spans = Arc<Mutex<Vec<Span>>>;

/// A tool that sleeps `input.ms`, records its span under `input.id` and fails when `input.fail` is true.
struct Slow {
    def: ToolDef,
    kind: ActionKind,
    ask: Option<String>,
    spans: Spans,
}

impl Slow {
    fn new(name: &str, read_only: bool, ask: Option<&str>, spans: &Spans) -> Slow {
        Slow {
            def: ToolDef { name: name.into(), description: format!("slow {name}"), schema: json!({"type": "object"}), read_only },
            kind: if read_only { ActionKind::Read } else { ActionKind::Write },
            ask: ask.map(str::to_string),
            spans: spans.clone(),
        }
    }
}

impl Tool for Slow {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input.to_string()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let mut action = Action::new(self.kind, format!("{} {input}", self.def.name));
        action.ask = self.ask.clone();
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let label = input["id"].as_str().unwrap_or("?").to_string();
            let start = Instant::now();
            tokio::time::sleep(Duration::from_millis(input["ms"].as_u64().unwrap_or(0))).await;
            self.spans.lock().unwrap().push(Span { label: label.clone(), start, end: Instant::now() });
            if input["fail"].as_bool().unwrap_or(false) {
                return ToolOutput::failed(format!("failed {label}"));
            }
            ToolOutput::ok(format!("ran {label}"))
        })
    }
}

/// Every call is allowed, so the tests are about timing and order only.
struct AllowAll;

impl Permissions for AllowAll {
    fn check<'a>(&'a self, _req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async { Verdict::Allow { by: Approval::Mode } })
    }

    fn remember(&self, _req: &PermissionRequest<'_>) {}

    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }

    fn set_mode(&self, _mode: PermissionMode) -> Result<(), String> {
        Ok(())
    }
}

fn call(id: &str, tool: &str, ms: u64) -> (String, String, Value) {
    (format!("call-{id}"), tool.to_string(), json!({ "id": id, "ms": ms }))
}

struct Ran {
    env: Env,
    session: SessionId,
    events: Vec<Event>,
    script: ScriptedProvider,
    spans: Vec<Span>,
}

impl Ran {
    fn span(&self, label: &str) -> &Span {
        self.spans.iter().find(|s| s.label == label).unwrap_or_else(|| panic!("no span {label}: {:?}", self.spans))
    }

    fn db(&self) -> Db {
        self.env.db()
    }
}

fn overlap(a: &Span, b: &Span) -> bool {
    a.start < b.end && b.start < a.end
}

/// Opens a session whose model answers with `calls` in one reply and then ends; `kernel` is the flag.
async fn open_session(
    env: &Env,
    kernel: bool,
    script: ScriptedProvider,
    approvals: Approvals,
    spans: &Spans,
    ask_policy: Option<Arc<CountingPolicy>>,
    ask: Option<&str>,
) -> (FrontEnd, teff_core::session::SessionHandle) {
    env.without_plan();
    let mut prepared = prepare_in(TeffHome::at(env.home()), &env.root).unwrap();
    prepared.settings.workflow.kernel.enabled = kernel;
    let tools = Tools(vec![
        Arc::new(Slow::new("slow", true, ask, spans)),
        Arc::new(Slow::new("slow_write", false, None, spans)),
    ]);
    let options = SessionOptions {
        approvals,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.tools(Arc::new(tools));
            match ask_policy {
                Some(policy) => b.permissions(policy),
                None => b.permissions(Arc::new(AllowAll)),
            };
        })),
        ..Default::default()
    };
    open(prepared, options).unwrap()
}

async fn run(kernel: bool, calls: Vec<(String, String, Value)>) -> Ran {
    let env = Env::new();
    let spans: Spans = Arc::default();
    let refs: Vec<(&str, &str, Value)> = calls.iter().map(|(id, tool, input)| (id.as_str(), tool.as_str(), input.clone())).collect();
    let script = ScriptedProvider::new(vec![tool_reply("", &refs), text_reply("done")]);
    let (mut front, handle) = open_session(&env, kernel, script.clone(), Approvals::DenyAll, &spans, None, None).await;
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let spans = spans.lock().unwrap().clone();
    Ran { env, session, events, script, spans }
}

/// The span from the first start to the last end.
fn wall(spans: &[Span]) -> Duration {
    let start = spans.iter().map(|s| s.start).min().unwrap();
    let end = spans.iter().map(|s| s.end).max().unwrap();
    end - start
}

fn result_ids(message: &teff_provider::Message) -> Vec<String> {
    message
        .parts
        .iter()
        .filter_map(|p| if let Part::ToolResult { id, .. } = p { Some(id.clone()) } else { None })
        .collect()
}

#[tokio::test]
async fn two_slow_reads_run_together() {
    let calls = || vec![call("a", "slow", 300), call("b", "slow", 300)];
    let on = run(true, calls()).await;
    assert!(wall(&on.spans) < Duration::from_millis(500), "flag on: {:?}", wall(&on.spans));
    let off = run(false, calls()).await;
    assert!(wall(&off.spans) > Duration::from_millis(550), "flag off: {:?}", wall(&off.spans));
}

#[tokio::test]
async fn results_are_stored_in_call_order() {
    let ran = run(true, vec![call("first", "slow", 300), call("second", "slow", 10)]).await;
    assert!(ran.span("second").end < ran.span("first").end, "the second call finishes first");
    let requests = ran.script.requests();
    let tool_message = requests[1].messages.iter().find(|m| m.role == MsgRole::Tool).expect("a Tool message in the second request");
    assert_eq!(result_ids(tool_message), ["call-first", "call-second"], "the history is in call order");
    let rows = loop_common::read_session(&ran.db(), &ran.session);
    let logged = rows.iter().find(|r| r.role == "tool").and_then(|r| r.content.clone()).expect("a logged tool message");
    let (first, second) = (logged.find("ran first"), logged.find("ran second"));
    assert!(first.is_some() && second.is_some() && first < second, "the log is in call order: {logged}");
}

#[tokio::test]
async fn write_call_runs_alone() {
    let ran = run(
        true,
        vec![call("r1", "slow", 200), call("r2", "slow", 200), call("w", "slow_write", 200), call("r3", "slow", 200)],
    )
    .await;
    assert!(overlap(ran.span("r1"), ran.span("r2")), "the two reads before the write run together");
    for other in ["r1", "r2", "r3"] {
        assert!(!overlap(ran.span("w"), ran.span(other)), "the write overlaps {other}");
    }
    assert!(ran.span("r3").start >= ran.span("w").end, "the read after the write starts when it ended");
}

#[tokio::test]
async fn failed_call_does_not_cancel_siblings() {
    let mut failing = call("bad", "slow", 300);
    failing.2["fail"] = json!(true);
    let ran = run(true, vec![call("good1", "slow", 300), failing, call("good2", "slow", 300)]).await;
    let requests = ran.script.requests();
    let tool_message = requests[1].messages.iter().find(|m| m.role == MsgRole::Tool).expect("a Tool message");
    let results: Vec<(String, bool)> = tool_message
        .parts
        .iter()
        .filter_map(|p| if let Part::ToolResult { id, is_error, .. } = p { Some((id.clone(), *is_error)) } else { None })
        .collect();
    assert_eq!(
        results,
        [("call-good1".to_string(), false), ("call-bad".to_string(), true), ("call-good2".to_string(), false)]
    );
}

#[tokio::test]
async fn approvals_are_serialised() {
    let env = Env::new();
    let spans: Spans = Arc::default();
    let calls = [("p1", "slow", json!({ "id": "p1", "ms": 10 })), ("p2", "slow", json!({ "id": "p2", "ms": 10 }))];
    let script = ScriptedProvider::new(vec![tool_reply("", &calls), text_reply("done")]);
    let policy = Arc::new(CountingPolicy::default());
    let (mut front, handle) = open_session(&env, true, script, Approvals::Interactive, &spans, Some(policy), Some("touches secrets")).await;
    started(&mut front).await;
    prompt(&mut front, "go").await;
    let first = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request: first_request, call: first_call, .. }) = first.last().cloned() else {
        panic!("an approval request")
    };
    assert_eq!(first_call.map(|c| c.0), Some("p1".to_string()));
    let mut during = Vec::new();
    while let Ok(event) = tokio::time::timeout(Duration::from_millis(400), next_event(&mut front)).await {
        during.push(event);
    }
    assert!(!during.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })), "one pending approval at a time: {during:?}");
    approve(&mut front, &first_request, ApprovalDecision::AllowOnce).await;
    let second = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request: second_request, call: second_call, .. }) = second.last().cloned() else {
        panic!("a second approval request")
    };
    assert_eq!(second_call.map(|c| c.0), Some("p2".to_string()));
    approve(&mut front, &second_request, ApprovalDecision::AllowOnce).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    assert_eq!(spans.lock().unwrap().len(), 2, "both calls ran");
}

#[tokio::test]
async fn flag_off_matches_old_order() {
    let ran = run(false, vec![call("a", "slow", 5), call("b", "slow", 5)]).await;
    let order: Vec<String> = ran
        .events
        .iter()
        .filter_map(|e| match e {
            Event::ToolStarted { call, .. } => Some(format!("started {}", call.0)),
            Event::ToolFinished { call, .. } => Some(format!("finished {}", call.0)),
            _ => None,
        })
        .collect();
    assert_eq!(order, ["started call-a", "finished call-a", "started call-b", "finished call-b"]);
}
