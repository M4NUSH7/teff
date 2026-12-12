//! Shared setup for the `orchestrators_*` tests: a provider that answers by what a request
//! asks (so the order of the handoff's own calls does not matter), and a tool that starts an
//! owned child process and waits for its turn to be cancelled.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use futures_util::stream;
use serde_json::{Value, json};
use teff_core::exec::{OwnedChild, owners};
use teff_core::protocol::{Event, FrontEnd, Op, OrchestratorInfo, OrchestratorState, ToolStatus};
use teff_core::testing::{text_reply, tool_reply};
use teff_core::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};
use teff_provider::{ChatRequest, EventStream, Part, Provider, ProviderError, Role as MsgRole, StreamEvent};
use tokio::sync::Semaphore;

pub const PROBE: &str = "Reply with one line: the next step you will take.";

pub enum Reply {
    Events(Vec<StreamEvent>),
    Fail(ProviderError),
}

type Answer = Arc<dyn Fn(&ChatRequest) -> Reply + Send + Sync>;
type Hold = Arc<dyn Fn(&ChatRequest) -> bool + Send + Sync>;

/// Answers each request with `answer` and records it; the requests `hold` selects wait for a permit.
#[derive(Clone)]
pub struct Router {
    seen: Arc<Mutex<Vec<ChatRequest>>>,
    answer: Answer,
    hold: Option<Hold>,
    gate: Arc<Semaphore>,
}

impl Router {
    pub fn new(answer: impl Fn(&ChatRequest) -> Reply + Send + Sync + 'static) -> Self {
        Router { seen: Arc::new(Mutex::new(Vec::new())), answer: Arc::new(answer), hold: None, gate: Arc::new(Semaphore::new(0)) }
    }

    /// Holds the answers of the requests `hold` selects until [`Router::release`].
    pub fn holding(mut self, hold: impl Fn(&ChatRequest) -> bool + Send + Sync + 'static) -> Self {
        self.hold = Some(Arc::new(hold));
        self
    }

    pub fn release(&self, n: usize) {
        self.gate.add_permits(n);
    }

    /// The standard script: a summary for the handoff document, a line for the probe, `RUN-SLOW`
    /// calls the `slow` tool, `RUN-EXPLORE` spawns an explorer, a subagent returns its result,
    /// a request after tool results ends the turn, everything else answers `ok`.
    pub fn standard() -> Self {
        Router::new(standard_answer)
    }

    pub fn requests(&self) -> Vec<ChatRequest> {
        self.seen.lock().unwrap().clone()
    }

    /// The requests of an orchestrator (those that offer `spawn`).
    pub fn orchestrator_requests(&self) -> Vec<ChatRequest> {
        self.requests().into_iter().filter(|r| has_tool(r, "spawn")).collect()
    }
}

impl Provider for Router {
    fn id(&self) -> &str {
        "router"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(req.clone());
            let answer = (self.answer)(req);
            if self.hold.as_ref().is_some_and(|hold| hold(req)) {
                self.gate.acquire().await.expect("the gate stays open").forget();
            }
            match answer {
                Reply::Events(events) => Ok(Box::pin(stream::iter(events.into_iter().map(Ok))) as EventStream),
                Reply::Fail(e) => Err(e),
            }
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(vec!["router".to_string()]) })
    }
}

/// The script of [`Router::standard`].
pub fn standard_answer(req: &ChatRequest) -> Reply {
    if system_text(req).contains("Write one paragraph") {
        return Reply::Events(text_reply("Next: read the loop output."));
    }
    if !has_tool(req, "spawn") {
        return Reply::Events(text_reply(&explore_ret("found the parser")));
    }
    let Some(last) = last_real(req) else { return Reply::Events(text_reply("ok")) };
    let text = message_text(last);
    Reply::Events(match last.role {
        MsgRole::Tool => text_reply("done"),
        _ if text == PROBE => text_reply("Check the loop output next."),
        _ if text.contains("RUN-STUCK") => tool_reply("", &[("c1", "stuck", json!({}))]),
        _ if text.contains("RUN-SLOW") => tool_reply("", &[("c1", "slow", json!({}))]),
        _ if text.contains("RUN-EXPLORE") => tool_reply(
            "",
            &[("s1", "spawn", json!({"agents": [{"role": "explore", "goal": "find the parser", "context": []}]}))],
        ),
        _ => text_reply("ok"),
    })
}

pub fn explore_ret(summary: &str) -> String {
    json!({"files": ["a.rs"], "snippets": [{"location": "a.rs:1", "text": "fn a()"}], "summary": summary}).to_string()
}

pub fn has_tool(req: &ChatRequest, name: &str) -> bool {
    req.tools.iter().any(|t| t.name == name)
}

pub fn system_text(req: &ChatRequest) -> String {
    req.system
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn message_text(m: &teff_provider::Message) -> String {
    m.parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => t.clone(),
            Part::ToolResult { content, .. } => content.clone(),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last message the model was asked to answer: the one before the per-turn dynamic block.
pub fn last_real(req: &ChatRequest) -> Option<&teff_provider::Message> {
    let mut messages = req.messages.iter().rev();
    let last = messages.next()?;
    if last.role == MsgRole::User && message_text(last).lines().any(|l| l.starts_with("date ")) {
        messages.next()
    } else {
        Some(last)
    }
}

pub fn request_text(req: &ChatRequest) -> String {
    req.messages.iter().map(message_text).collect::<Vec<_>>().join("\n")
}

/// What the `slow` tool shares with the test: a permit per child started, and the children.
#[derive(Clone)]
pub struct Slow {
    pub started: Arc<Semaphore>,
    pub children: Arc<Mutex<Vec<OwnedChild>>>,
}

impl Default for Slow {
    fn default() -> Self {
        Self::new()
    }
}

impl Slow {
    pub fn new() -> Self {
        Slow { started: Arc::new(Semaphore::new(0)), children: Arc::new(Mutex::new(Vec::new())) }
    }

    /// True once every child the tool started has exited.
    pub fn all_exited(&self) -> bool {
        self.children
            .lock()
            .unwrap()
            .iter_mut()
            .all(|c| matches!(c.child_mut().try_wait(), Ok(Some(_))))
    }
}

/// Starts a long-lived child owned by the calling session, then waits for the turn to be cancelled.
struct SlowTool {
    def: ToolDef,
    shared: Slow,
}

impl Tool for SlowTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, _input: &Value) -> String {
        "long process".into()
    }

    fn actions(&self, _input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![Action::new(ActionKind::Read, "echo")])
    }

    fn call<'a>(&'a self, _input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let owner = owners().owner(&cx.session.0, None).expect("an owner");
            let mut cmd = if cfg!(windows) {
                let mut c = tokio::process::Command::new("ping");
                c.args(["-n", "120", "127.0.0.1"]);
                c
            } else {
                let mut c = tokio::process::Command::new("sleep");
                c.arg("120");
                c
            };
            cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            self.shared.children.lock().unwrap().push(owner.spawn(cmd).expect("the child starts"));
            self.shared.started.add_permits(1);
            let mut cancel = cx.cancel.clone();
            while !*cancel.borrow_and_update() {
                if cancel.changed().await.is_err() {
                    break;
                }
            }
            let mut out = ToolOutput::ok("cancelled");
            out.status = ToolStatus::Ok;
            out
        })
    }
}

/// Provides the `slow` tool to every agent.
pub struct SlowTools(pub Slow);

impl ToolProvider for SlowTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let def = ToolDef {
            name: "slow".into(),
            description: "Starts a long process and waits.".into(),
            schema: json!({"type": "object", "properties": {}}),
            read_only: true,
        };
        vec![Arc::new(SlowTool { def, shared: self.0.clone() })]
    }
}

/// What the `stuck` tool shares with the test: a permit when it starts.
#[derive(Clone)]
pub struct Stuck {
    pub entered: Arc<Semaphore>,
}

impl Default for Stuck {
    fn default() -> Self {
        Self::new()
    }
}

impl Stuck {
    pub fn new() -> Self {
        Stuck { entered: Arc::new(Semaphore::new(0)) }
    }
}

/// Never returns and ignores cancellation: the turn stops only when the agent loop drops the call.
struct StuckTool {
    def: ToolDef,
    shared: Stuck,
}

impl Tool for StuckTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, _input: &Value) -> String {
        "stuck".into()
    }

    fn actions(&self, _input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![Action::new(ActionKind::Read, "echo")])
    }

    fn call<'a>(&'a self, _input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            self.shared.entered.add_permits(1);
            std::future::pending::<ToolOutput>().await
        })
    }
}

/// Provides the `stuck` tool to every agent.
pub struct StuckTools(pub Stuck);

impl ToolProvider for StuckTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let def = ToolDef {
            name: "stuck".into(),
            description: "Waits and ignores cancellation.".into(),
            schema: json!({"type": "object", "properties": {}}),
            read_only: true,
        };
        vec![Arc::new(StuckTool { def, shared: self.0.clone() })]
    }
}

pub async fn command(front: &mut FrontEnd, name: &str, args: &str) {
    front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.unwrap();
}

/// The list and current of an `Orchestrators` event.
pub fn orchestrators(event: &Event) -> Option<(&Vec<OrchestratorInfo>, &str)> {
    match event {
        Event::Orchestrators { list, current } => Some((list, current.0.as_str())),
        _ => None,
    }
}

/// The states in an `Orchestrators` event, as `n:state` words in list order.
pub fn states(list: &[OrchestratorInfo]) -> Vec<(u32, OrchestratorState)> {
    list.iter().map(|i| (i.n, i.state)).collect()
}

/// The text of every `Finding` block in `events`.
pub fn findings(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind: teff_core::protocol::TextKind::Finding, text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub fn error_messages(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}
