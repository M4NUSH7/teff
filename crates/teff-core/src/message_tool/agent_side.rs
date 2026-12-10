//! The agent-side `message`: a question, a deviation appeal, progress or a needs-override request.

use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::{Core, clip, off};
use crate::contract::Outcome;
use crate::mailbox::{Addr, NewMessage, PostError, Reply};
use crate::protocol::{Decision, MessageKind, ToolStatus};
use crate::tool::{Action, ActionError, ActionKind, Tool, ToolCx, ToolDef, ToolOutput};

const PROGRESS_WINDOW: Duration = Duration::from_secs(10);
const QUESTION_DEFAULT: &str = "no answer in time; continue with your best judgement and state the assumption in your return";
const OVERRIDE_DEFAULT: &str = "no override given; do not attempt the action";
const HEADLESS_DEFAULT: &str = "no one can answer in a headless run; finish what you can and say what you could not do in your summary";
const ADJUSTED: &str = "orchestrator: ";

pub(super) struct AgentMessage {
    def: ToolDef,
    core: Core,
}

impl AgentMessage {
    pub fn new(core: Core) -> Self {
        let def = ToolDef {
            name: "message".into(),
            description: "Tell the orchestrator something. question: ask and wait for the answer. deviation: ask to \
                do something outside your brief (list the files in paths) and wait for the decision. needs_override: \
                report that a rule blocks the task and wait. progress: a short note, no wait."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "kind": {"type": "string", "enum": ["question", "deviation", "progress", "needs_override"]},
                    "subject": {"type": "string", "maxLength": 120},
                    "body": {"type": "string"},
                    "paths": {"type": "array", "items": {"type": "string"}}
                },
                "required": ["kind", "subject"]
            }),
            read_only: false,
        };
        Self { def, core }
    }
}

struct Req {
    kind: MessageKind,
    subject: String,
    body: String,
    paths: Vec<String>,
}

fn parse(input: &Value) -> Result<Req, String> {
    let kind = input
        .get("kind")
        .and_then(Value::as_str)
        .and_then(MessageKind::parse)
        .filter(|k| matches!(k, MessageKind::Question | MessageKind::Deviation | MessageKind::Progress | MessageKind::NeedsOverride))
        .ok_or("`kind` is one of question, deviation, progress, needs_override")?;
    let subject = input.get("subject").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let subject = subject.ok_or("missing `subject`")?.to_string();
    let body = input.get("body").and_then(Value::as_str).unwrap_or("").to_string();
    let paths = match input.get("paths") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(String::from).ok_or("`paths` must be an array of strings"))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("`paths` must be an array of strings".into()),
    };
    Ok(Req { kind, subject, body, paths })
}

fn cancelled() -> ToolOutput {
    let mut out = ToolOutput::failed("cancelled");
    out.status = ToolStatus::Cancelled;
    out
}

impl Tool for AgentMessage {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        let text = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
        clip(&format!("{} {}", text("kind"), text("subject")), 80)
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let req = parse(input)?;
        // Internal is always allowed and matches no user rule; Read would meet `read` deny rules.
        Ok(vec![Action::new(ActionKind::Internal, format!("message {}", req.kind.as_str()))])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let req = match parse(&input) {
                Ok(r) => r,
                Err(e) => return ToolOutput::failed(e),
            };
            // The sender is the calling agent; nothing in the input names one.
            let Some(agent) = cx.agent.clone() else { return ToolOutput::failed("message is for subagents; this session is not one") };
            let contract = self.core.book().and_then(|b| b.get(&agent));
            let parent = self.core.manager.parent_of(&agent).or_else(|| contract.as_ref().map(|c| c.session.clone()));
            let Some(session) = parent else { return ToolOutput::failed("no orchestrator to message") };
            let has_contract = contract.is_some();
            let detail = (!req.paths.is_empty()).then(|| json!({ "paths": req.paths }));
            let new = |kind: MessageKind, blocking: bool| NewMessage {
                session: session.clone(),
                from: agent.clone(),
                to: Addr::Orchestrator,
                kind,
                task: contract.as_ref().and_then(|c| c.task.clone()),
                subject: req.subject.clone(),
                body: req.body.clone(),
                detail: detail.clone(),
                blocking,
            };
            let timeout = cx.settings.workflow.agents.message_timeout_s;
            match req.kind {
                MessageKind::Question => self.ask(cx, new(MessageKind::Question, true), (Decision::Answer, QUESTION_DEFAULT), timeout).await,
                MessageKind::NeedsOverride => {
                    self.ask(cx, new(MessageKind::NeedsOverride, true), (Decision::Deny, OVERRIDE_DEFAULT), timeout).await
                }
                MessageKind::Deviation => match (self.core.gate(), has_contract) {
                    (Some(gate), true) => self.appeal(&gate, cx, &req).await,
                    _ => self.ask(cx, new(MessageKind::Question, true), (Decision::Answer, QUESTION_DEFAULT), timeout).await,
                },
                _ => self.progress(&agent, new(MessageKind::Progress, false)).await,
            }
        })
    }
}

impl AgentMessage {
    /// A blocking message and what its answer, default or cancel says to the agent.
    async fn ask(&self, cx: &ToolCx, new: NewMessage, default: (Decision, &str), timeout: u32) -> ToolOutput {
        let mut cancel = cx.cancel.clone();
        // [SOT:message:headless] With no one able to answer, the ask takes this default at once and says so.
        let headless = !self.core.mailbox.has_responder(&new.session);
        let default = if headless { (default.0, HEADLESS_DEFAULT) } else { default };
        match self.core.mailbox.ask(new, (default.0, default.1.into()), &mut cancel).await {
            Ok(Reply::Defaulted { decision: Decision::Answer, text }) if headless => ToolOutput::ok(text),
            Ok(Reply::Answered { decision: Decision::Deny, text, by }) if text.is_empty() => {
                ToolOutput::ok(format!("denied: denied by the {}", by.as_str()))
            }
            Ok(Reply::Answered { decision: Decision::Deny, text, .. }) => ToolOutput::ok(format!("denied: {text}")),
            Ok(Reply::Answered { text, by, .. }) => ToolOutput::ok(format!("answer from {}: {text}", by.as_str())),
            Ok(Reply::Defaulted { decision: Decision::Deny, text }) => ToolOutput::ok(format!("denied: {text}")),
            Ok(Reply::Defaulted { text, .. }) => ToolOutput::ok(format!("no answer within {timeout}s: {text}")),
            Ok(Reply::Cancelled) => cancelled(),
            Err(e) => ToolOutput::failed(e.to_string()),
        }
    }

    /// The agent's own request to the orchestrator, through the contract's gate.
    async fn appeal(&self, gate: &crate::contract::DeviationGate, cx: &ToolCx, req: &Req) -> ToolOutput {
        let (mut kept, mut granted, mut outside) = (Vec::new(), Vec::new(), 0);
        for path in &req.paths {
            match cx.rel(&cx.resolve(path)).filter(|r| r.as_str() != ".") {
                Some(rel) => {
                    kept.push(path.clone());
                    granted.push(rel);
                }
                None => outside += 1,
            }
        }
        let ignored = if outside > 0 { format!("; ignored: {}", vec!["<outside>"; outside].join(", ")) } else { String::new() };
        match gate.appeal(cx, &req.subject, &req.body, &kept).await {
            Outcome::Allow { .. } if granted.is_empty() => ToolOutput::ok(format!("approved{ignored}")),
            Outcome::Allow { .. } => ToolOutput::ok(format!("approved; granted: {}{ignored}", granted.join(", "))),
            Outcome::Refuse { reason } => match reason.strip_prefix(ADJUSTED) {
                Some(text) => ToolOutput::ok(format!("adjusted: {text}{ignored}")),
                None => ToolOutput::ok(format!("denied: {reason}{ignored}")),
            },
        }
    }

    /// Stored without waiting; at most one per agent in the window.
    async fn progress(&self, agent: &crate::protocol::AgentId, new: NewMessage) -> ToolOutput {
        let recent = {
            let at = self.core.progress.lock().unwrap_or_else(|p| p.into_inner());
            at.get(agent).is_some_and(|t| t.elapsed() < PROGRESS_WINDOW)
        };
        if recent {
            return ToolOutput::ok("skipped (too frequent)");
        }
        let mailbox = self.core.mailbox.clone();
        match off(move || mailbox.post(new)).await {
            Ok(Ok(_)) => {
                self.core.progress.lock().unwrap_or_else(|p| p.into_inner()).insert(agent.clone(), Instant::now());
                ToolOutput::ok("noted")
            }
            Ok(Err(e @ PostError::Full { .. })) => ToolOutput::failed(e.to_string()),
            Ok(Err(e)) => ToolOutput::failed(format!("message not stored: {e}")),
            Err(e) => ToolOutput::failed(format!("message not stored: {e}")),
        }
    }
}
