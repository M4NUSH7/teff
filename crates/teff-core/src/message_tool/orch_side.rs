//! The orchestrator-side `message`: list open messages, answer one, redirect or stop an agent, wait.

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::wait::{listing, wait_for};
use super::{Core, clip, off};
use crate::mailbox::{Addr, NewMessage};
use crate::protocol::{AgentId, DecidedBy, Decision, MessageKind};
use crate::tool::{Action, ActionError, ActionKind, Tool, ToolCx, ToolDef, ToolOutput};

pub(super) struct OrchMessage {
    def: ToolDef,
    core: Core,
}

impl OrchMessage {
    pub fn new(core: Core) -> Self {
        let def = ToolDef {
            name: "message".into(),
            description: "Talk to your subagents; give exactly one of list, id, agent or wait. list: open messages. \
                id with decision (answer, approve, deny, adjust) and text: answer a message; a question takes answer, \
                a deviation approve, deny or adjust, an override request answer or deny. agent with kind (redirect \
                or stop) and text: redirect or stop a running agent. wait: hold until something new arrives."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "list": {"type": "boolean"},
                    "id": {"type": "integer"},
                    "decision": {"type": "string", "enum": ["answer", "approve", "deny", "adjust"]},
                    "agent": {"type": "string"},
                    "kind": {"type": "string", "enum": ["redirect", "stop"]},
                    "text": {"type": "string"},
                    "wait": {"type": "boolean"}
                }
            }),
            read_only: false,
        };
        Self { def, core }
    }
}

enum Mode {
    List,
    Answer { id: i64, decision: Decision, text: String },
    Direct { agent: AgentId, stop: bool, text: String },
    Wait,
}

fn parse(input: &Value) -> Result<Mode, String> {
    let flag = |k: &str| input.get(k).and_then(Value::as_bool) == Some(true);
    let has = |k: &str| input.get(k).is_some_and(|v| !v.is_null());
    if [flag("list"), flag("wait"), has("id"), has("agent")].into_iter().filter(|m| *m).count() != 1 {
        return Err("give exactly one of: list, id (answer a message), agent (redirect or stop), wait".into());
    }
    let text = input.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    if flag("list") {
        return Ok(Mode::List);
    }
    if flag("wait") {
        return Ok(Mode::Wait);
    }
    if has("id") {
        let id = input.get("id").and_then(Value::as_i64).ok_or("`id` is the number of a message")?;
        let decision = input.get("decision").and_then(Value::as_str).and_then(Decision::parse);
        let decision = decision.ok_or("`decision` is one of answer, approve, deny, adjust")?;
        return Ok(Mode::Answer { id, decision, text });
    }
    let agent = input.get("agent").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty());
    let agent = AgentId(agent.ok_or("`agent` names an agent")?.to_string());
    match input.get("kind").and_then(Value::as_str) {
        Some("redirect") if text.trim().is_empty() => Err("redirect needs `text`".into()),
        Some("redirect") => Ok(Mode::Direct { agent, stop: false, text }),
        Some("stop") => Ok(Mode::Direct { agent, stop: true, text }),
        _ => Err("`kind` is redirect or stop".into()),
    }
}

impl Tool for OrchMessage {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        match parse(input) {
            Ok(Mode::List) => "list".into(),
            Ok(Mode::Wait) => "wait".into(),
            Ok(Mode::Answer { id, decision, .. }) => format!("#{id} {}", decision.as_str()),
            Ok(Mode::Direct { agent, stop, .. }) => format!("{} {}", if stop { "stop" } else { "redirect" }, agent.0),
            Err(_) => String::new(),
        }
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        parse(input)?;
        Ok(vec![Action::new(ActionKind::Other, format!("message {}", self.target(input)))])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            // A second guard: the answering side is never usable from a subagent session.
            if cx.agent.is_some() {
                return ToolOutput::failed("only the orchestrator answers messages");
            }
            let mode = match parse(&input) {
                Ok(m) => m,
                Err(e) => return ToolOutput::failed(e),
            };
            match mode {
                Mode::List => self.list(cx),
                Mode::Wait => wait_for(&self.core, cx).await,
                Mode::Answer { id, decision, text } => self.answer(id, decision, text).await,
                Mode::Direct { agent, stop, text } => self.direct(cx, agent, stop, text).await,
            }
        })
    }
}

impl OrchMessage {
    fn list(&self, cx: &ToolCx) -> ToolOutput {
        let open = self.core.mailbox.open(&cx.session);
        if open.is_empty() {
            return ToolOutput::ok("no open messages");
        }
        let max = cx.settings.workflow.agents.digest_max as usize;
        let shown: Vec<i64> = open.iter().take(max).filter(|m| m.blocking).map(|m| m.id).collect();
        self.core.mailbox.mark_seen(&shown);
        ToolOutput::ok(listing(&open, max, true)).with_summary(format!("{} open messages", open.len()))
    }

    async fn answer(&self, id: i64, decision: Decision, text: String) -> ToolOutput {
        let mailbox = self.core.mailbox.clone();
        let done = off(move || mailbox.answer(id, decision, &text, DecidedBy::Orchestrator)).await;
        match done {
            Ok(Ok(m)) => {
                self.core.mailbox.mark_seen(&[id]);
                ToolOutput::ok(format!("answered #{id}: {}", m.decision.map_or("done", Decision::as_str)))
            }
            Ok(Err(e)) => ToolOutput::failed(e.to_string()),
            Err(e) => ToolOutput::failed(format!("the message store failed: {e}")),
        }
    }

    /// Redirect puts the text in the agent's inbox; stop interrupts it. Both leave a row.
    async fn direct(&self, cx: &ToolCx, agent: AgentId, stop: bool, text: String) -> ToolOutput {
        let text = text.trim().to_string();
        if stop {
            if !self.core.manager.interrupt(&agent) {
                return ToolOutput::failed(format!("{} is not running", agent.0));
            }
            self.core.mailbox.cancel_agent(&agent);
        } else if let Err(e) = self.core.manager.redirect(&agent, format!("redirect from the orchestrator: {text}")) {
            return ToolOutput::failed(e);
        }
        let kind = if stop { MessageKind::Stop } else { MessageKind::Redirect };
        let subject = if text.is_empty() { format!("stop {}", agent.0) } else { clip(&text, 100) };
        let new = NewMessage {
            session: cx.session.clone(),
            from: AgentId("orchestrator".into()),
            to: Addr::Agent(agent.clone()),
            kind,
            task: None,
            subject,
            body: text,
            detail: None,
            blocking: false,
        };
        let mailbox = self.core.mailbox.clone();
        let verb = if stop { "stopped" } else { "redirected" };
        match off(move || mailbox.post(new)).await {
            Ok(Ok(_)) => ToolOutput::ok(format!("{verb} {}", agent.0)),
            Ok(Err(e)) => ToolOutput::ok(format!("{verb} {} (not recorded: {e})", agent.0)),
            Err(e) => ToolOutput::ok(format!("{verb} {} (not recorded: {e})", agent.0)),
        }
    }
}
