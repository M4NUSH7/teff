use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::{Addr, Mailbox, Message};
use crate::commands::{Command, CommandSpec, Registry};
use crate::engine::{CommandCx, EngineBuilder};
use crate::protocol::{AgentId, DecidedBy, Decision, Event, MessageKind, TextKind};
use crate::subagents::Manager;
use crate::subagents::display::{ResolveError, resolve};

// [SOT:msg:reply] /reply command
pub struct ReplyCommand {
    mailbox: Arc<Mailbox>,
    spec: CommandSpec,
}

impl ReplyCommand {
    fn new(mailbox: Arc<Mailbox>) -> Self {
        Self {
            mailbox,
            spec: CommandSpec::new(
                "reply",
                "Answer an agent's open message",
                "[id] [approve|deny|adjust] <text>",
            ),
        }
    }

    async fn list(&self, open: &[Message], cx: &mut CommandCx<'_>) {
        let text = if open.is_empty() {
            "no open messages".to_owned()
        } else {
            let manager = cx.get::<Manager>();
            open.iter()
                .map(|m| {
                    let who = manager.as_ref().and_then(|g| g.display_of(&m.from)).map_or_else(|| m.from.0.clone(), |d| format!("{} {d}", m.from.0));
                    format!("#{} {who} {}: {}", m.id, m.kind.as_str(), m.subject)
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let _ = cx
            .events()
            .send(Event::Text {
                kind: TextKind::Finding,
                text,
                done: true,
            })
            .await;
    }
}

fn split(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace)
        .map_or((text, ""), |(head, tail)| (head, tail.trim_start()))
}

/// The agent a first word names (a display id or an internal label); `Err` when it names several.
fn agent_named(head: &str, cx: &CommandCx<'_>) -> Result<Option<AgentId>, String> {
    let Some(manager) = cx.get::<Manager>() else {
        return Ok(None);
    };
    match resolve(head, &manager.known()) {
        Ok(found) => Ok(Some(found.agent)),
        Err(e @ ResolveError::Ambiguous(_)) => Err(e.to_string()),
        Err(ResolveError::None(_)) => Ok(None),
    }
}

fn allowed(kind: Option<MessageKind>) -> &'static str {
    match kind {
        Some(MessageKind::Question) => "answer (with text)",
        Some(MessageKind::Deviation) => "approve, deny, adjust (with text)",
        Some(MessageKind::NeedsOverride) => "answer (with text), deny",
        Some(_) => "none",
        None => "question: answer; deviation: approve, deny, adjust; needs_override: answer, deny",
    }
}

impl Command for ReplyCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let args = args.trim();
            let open: Vec<_> = self
                .mailbox
                .open(cx.session())
                .into_iter()
                .filter(|m| m.to == Addr::Orchestrator)
                .collect();
            if args.is_empty() {
                self.list(&open, cx).await;
                return;
            }
            let (head, tail) = split(args);
            let (id, body) = if let Ok(id) = head.parse::<i64>() {
                (id, tail)
            } else {
                match agent_named(head, cx) {
                    Err(message) => {
                        let _ = cx.events().send(Event::Error { message }).await;
                        return;
                    }
                    // a display id answers that agent's oldest open message
                    Ok(Some(agent)) => match open.iter().filter(|m| m.from == agent).map(|m| m.id).min() {
                        Some(id) => (id, tail),
                        None => {
                            let message = format!("no open message from {}", agent.0);
                            let _ = cx.events().send(Event::Error { message }).await;
                            return;
                        }
                    },
                    Ok(None) => match open.as_slice() {
                        [one] => (one.id, args),
                        _ => {
                            self.list(&open, cx).await;
                            return;
                        }
                    },
                }
            };
            let message = self
                .mailbox
                .get(id)
                .filter(|m| &m.session == cx.session() && m.to == Addr::Orchestrator);
            let Some(message) = message else {
                let _ = cx
                    .events()
                    .send(Event::Error {
                        message: format!("no such message; allowed decisions: {}", allowed(None)),
                    })
                    .await;
                return;
            };
            let (verb, rest) = split(body);
            let (decision, text) = match message.kind {
                MessageKind::Deviation => match Decision::parse(verb) {
                    Some(decision) => (decision, rest),
                    None => (Decision::Answer, body),
                },
                MessageKind::NeedsOverride if verb == "deny" => (Decision::Deny, rest),
                _ => (Decision::Answer, body),
            };
            if let Err(error) = self.mailbox.answer(id, decision, text, DecidedBy::User) {
                let _ = cx
                    .events()
                    .send(Event::Error {
                        message: format!(
                            "{error}; allowed decisions: {}",
                            allowed(Some(message.kind))
                        ),
                    })
                    .await;
            }
        })
    }
}

pub fn register(b: &mut EngineBuilder) {
    let Some(mailbox) = b.get::<Mailbox>() else {
        return;
    };
    b.get::<Registry>()
        .inspect(|r| r.register(Arc::new(ReplyCommand::new(mailbox))));
}
