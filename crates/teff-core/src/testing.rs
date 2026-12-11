//! Test support, behind the `testing` feature: a scripted provider, static models, an echo tool
//! and a harness that opens a session in a temporary global directory.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use futures_util::stream;
use serde_json::{Value, json};
use teff_provider::fallback::ModelKey;
use teff_provider::{
    Capabilities, ChatRequest, EventStream, Message, ModelEntry, Part, Provider, ProviderError,
    Role as MsgRole, StopReason, StreamEvent, Usage, WireFormat,
};

use crate::engine::EngineBuilder;
use crate::models::{ModelChoice, Models, PickError, Picked};
use crate::protocol::{FrontEnd, Role, ToolStatus};
use crate::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

/// One scripted answer.
pub enum Step {
    /// The events, then the end of the stream.
    Respond(Vec<StreamEvent>),
    /// `stream` itself fails.
    Fail(ProviderError),
    /// The events, then a stream that never ends (for interrupt tests).
    Hang(Vec<StreamEvent>),
}

struct Inner {
    script: VecDeque<Step>,
    requests: Vec<ChatRequest>,
}

/// A [`Provider`] replaying a queue of responses and recording every request it receives.
/// Cloning shares the queue and the record. Each request is checked for valid tool-call
/// pairing, as a real provider would.
#[derive(Clone)]
pub struct ScriptedProvider {
    inner: Arc<Mutex<Inner>>,
}

impl ScriptedProvider {
    pub fn new(responses: Vec<Vec<StreamEvent>>) -> Self {
        Self::steps(responses.into_iter().map(Step::Respond).collect())
    }

    pub fn steps(steps: Vec<Step>) -> Self {
        ScriptedProvider {
            inner: Arc::new(Mutex::new(Inner {
                script: steps.into(),
                requests: Vec::new(),
            })),
        }
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<ChatRequest> {
        self.lock().requests.clone()
    }

    /// Steps not yet used.
    pub fn remaining(&self) -> usize {
        self.lock().script.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl From<Vec<Vec<StreamEvent>>> for ScriptedProvider {
    fn from(v: Vec<Vec<StreamEvent>>) -> Self {
        ScriptedProvider::new(v)
    }
}

impl Provider for ScriptedProvider {
    fn id(&self) -> &str {
        "scripted"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let step = {
                let mut inner = self.lock();
                inner.requests.push(req.clone());
                inner.script.pop_front()
            };
            if let Err(message) = check_pairing(&req.messages) {
                return Err(ProviderError::BadRequest { message });
            }
            match step {
                Some(Step::Respond(events)) => {
                    let s = stream::iter(events.into_iter().map(Ok));
                    Ok(Box::pin(s) as EventStream)
                }
                Some(Step::Hang(events)) => {
                    let s = stream::iter(events.into_iter().map(Ok)).chain(stream::pending());
                    Ok(Box::pin(s) as EventStream)
                }
                Some(Step::Fail(e)) => Err(e),
                None => Err(ProviderError::BadRequest {
                    message: "the script is exhausted".into(),
                }),
            }
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(vec!["scripted-1".to_string()]) })
    }
}

use futures_util::StreamExt;

/// Every tool call is answered by exactly one result in the next message, and every result
/// answers a pending call.
pub fn check_pairing(messages: &[Message]) -> Result<(), String> {
    let mut pending: Vec<String> = Vec::new();
    for m in messages {
        match m.role {
            MsgRole::Assistant => {
                if !pending.is_empty() {
                    return Err(format!("tool calls without results: {pending:?}"));
                }
                pending = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolCall { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
            }
            MsgRole::Tool => {
                for p in &m.parts {
                    if let Part::ToolResult { id, .. } = p {
                        let Some(at) = pending.iter().position(|x| x == id) else {
                            return Err(format!("result for unknown call `{id}`"));
                        };
                        pending.remove(at);
                    }
                }
            }
            MsgRole::User => {
                if !pending.is_empty() {
                    return Err(format!("tool calls without results: {pending:?}"));
                }
            }
        }
    }
    if pending.is_empty() {
        Ok(())
    } else {
        Err(format!("tool calls without results: {pending:?}"))
    }
}

/// Default usage of the response helpers.
pub fn usage() -> Usage {
    Usage {
        input: 100,
        output: 10,
        cache_read: 50,
        cache_write: 5,
        reasoning: 2,
        cost_usd: None,
        response_id: None,
        cache_write_known: true,
    }
}

/// A response with text only.
pub fn text_reply(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(text.to_string()),
        StreamEvent::Usage(usage()),
        StreamEvent::Done {
            stop: StopReason::EndTurn,
            model_served: Some("scripted-1".into()),
        },
    ]
}

/// A response with optional narration and tool calls `(id, name, input)`.
pub fn tool_reply(text: &str, calls: &[(&str, &str, Value)]) -> Vec<StreamEvent> {
    let mut events = Vec::new();
    if !text.is_empty() {
        events.push(StreamEvent::TextDelta(text.to_string()));
    }
    for (i, (id, name, input)) in calls.iter().enumerate() {
        events.push(StreamEvent::ToolCallStart {
            index: i,
            id: (*id).into(),
            name: (*name).into(),
        });
        events.push(StreamEvent::ToolCallArgs {
            index: i,
            fragment: input.to_string(),
        });
        events.push(StreamEvent::ToolCallEnd { index: i });
    }
    events.push(StreamEvent::Usage(usage()));
    events.push(StreamEvent::Done {
        stop: StopReason::ToolUse,
        model_served: Some("scripted-1".into()),
    });
    events
}

/// A [`Models`] over one provider (or an ordered list, with the first non-failed entry used).
pub struct StaticModels {
    provider: Arc<dyn Provider>,
    window: u64,
    reports: Mutex<Vec<(ModelKey, ProviderError)>>,
}

impl StaticModels {
    pub fn new(provider: Arc<dyn Provider>) -> Self {
        StaticModels {
            provider,
            window: 100_000,
            reports: Mutex::new(Vec::new()),
        }
    }

    pub fn with_window(mut self, window: u64) -> Self {
        self.window = window;
        self
    }

    /// Errors passed to `report`.
    pub fn reports(&self) -> Vec<(ModelKey, ProviderError)> {
        self.reports.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn key() -> ModelKey {
        ModelKey {
            provider: "scripted".into(),
            model: "scripted-1".into(),
        }
    }
}

impl Models for StaticModels {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        Ok(Picked {
            provider: self.provider.clone(),
            key: Self::key(),
            entry: ModelEntry {
                id: "scripted-1".into(),
                format: WireFormat::ChatCompletions,
                base_url: None,
                context: self.window,
                max_output: 4096,
                price: None,
                caps: Capabilities {
                    image_input: false,
                    tools: true,
                    parallel_tools: true,
                    reasoning: false,
                    cache_breakpoints: false,
                },
            },
            effort: None,
        })
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.reports
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((key.clone(), err.clone()));
    }

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }

    fn choices(&self) -> Vec<ModelChoice> {
        vec![ModelChoice {
            image_input: false,
            key: Self::key(),
            variant: None,
            context: self.window,
            tools: true,
            reasoning: false,
            price: None,
            has_key: true,
        }]
    }
}

/// A read-only tool that returns its input as text.
pub struct EchoTool {
    def: ToolDef,
}

impl Default for EchoTool {
    fn default() -> Self {
        EchoTool {
            def: ToolDef {
                name: "echo".into(),
                description: "Returns its input.".into(),
                schema: json!({"type": "object", "properties": {"text": {"type": "string"}}}),
                read_only: true,
            },
        }
    }
}

impl Tool for EchoTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input.get("text").and_then(Value::as_str).unwrap_or("").chars().take(80).collect()
    }

    fn actions(&self, _input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![Action::new(ActionKind::Read, "echo")])
    }

    fn call<'a>(&'a self, input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let mut out = ToolOutput::ok(input.to_string());
            out.status = ToolStatus::Ok;
            out
        })
    }
}

/// Provides [`EchoTool`] to every agent.
#[derive(Default)]
pub struct EchoTools;

impl ToolProvider for EchoTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(EchoTool::default())]
    }
}

/// A temporary global directory next to `root`, so everything stays inside the caller's
/// temporary folder (pass a subfolder of it as `root`).
pub fn test_home(root: &Path) -> PathBuf {
    root.parent().unwrap_or(root).join("teff-home")
}

/// Opens a session for the project at `root` with `StaticModels` over `provider`, the echo
/// tool, interactive approvals and the default policy; `extra` runs last on the builder.
pub fn engine_with(
    root: &Path,
    provider: ScriptedProvider,
    approvals: Approvals,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> (FrontEnd, SessionHandle) {
    let home = test_home(root);
    let prepared = prepare_in(teff_store::TeffHome::at(&home), root).expect("prepare");
    let options = SessionOptions {
        approvals,
        builder: Some(Box::new(move |b: &mut EngineBuilder| {
            b.models(Arc::new(StaticModels::new(Arc::new(provider))));
            b.tools(Arc::new(EchoTools));
            extra(b);
        })),
        ..Default::default()
    };
    open(prepared, options).expect("open")
}

/// [`engine_with`] with the defaults.
pub fn engine_pair(root: &Path, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    engine_with(root, script, Approvals::Interactive, |_| {})
}
