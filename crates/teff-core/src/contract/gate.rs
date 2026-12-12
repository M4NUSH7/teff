//! The pause for an action outside the contract: lease, judge, orchestrator, grant and log.

use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Decoded};

use super::book::ContractBook;
use super::card::{card as build_card, one_line, question};
use super::{Contract, DeviationPolicy, Halt, OnUnapproved};
use crate::config::Settings;
use crate::config::schema::Enforce;
use crate::mailbox::{Addr, Mailbox, NewMessage, Reply};
use crate::protocol::{AgentId, DecidedBy, Decision, MessageKind};
use crate::subagents::Leases;
use crate::tool::{Action, ActionKind, ToolCx, WriteSet};

const SUBJECT_CUT: usize = 100;
const NO_DECISION: &str = "no decision in time; next: do the part your write set allows and say what you could not do";
const CANCELLED: &str = "cancelled; next: retry the call when you are ready";
const WRITE_REFUSAL: &str = "outside write_set:";
const NO_REASON: &str = "deviation refused: give a reason; add a `reason` string argument of 10 characters or more to the call";
const NO_REASON_APPEAL: &str = "deviation refused: give a reason; put it in the message body (10 characters or more)";

/// What the agent tried that its contract does not cover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deviation {
    Write { rel: String, tool: String },
    Shell { command: String },
    Tool { name: String },
}

impl Deviation {
    fn verb(&self) -> &'static str {
        match self {
            Deviation::Write { .. } => "write",
            Deviation::Shell { .. } => "run",
            Deviation::Tool { .. } => "use",
        }
    }

    /// What a repeat is matched on: a write and an edit of one file share a key.
    fn key(&self) -> String {
        format!("{}:{}", self.verb(), self.target())
    }

    fn target(&self) -> &str {
        match self {
            Deviation::Write { rel, .. } => rel,
            Deviation::Shell { command } => command,
            Deviation::Tool { name } => name,
        }
    }

    /// The file a write wants; only a write has one.
    fn rel(&self) -> Option<&str> {
        match self {
            Deviation::Write { rel, .. } => Some(rel),
            _ => None,
        }
    }

    fn action(&self) -> String {
        match self {
            Deviation::Write { rel, tool } => format!("{tool} {rel}"),
            Deviation::Shell { command } => format!("run {command}"),
            Deviation::Tool { name } => format!("use tool {name}"),
        }
    }

    fn why(&self, said: Option<&str>) -> String {
        let base = match self {
            Deviation::Write { .. } => "outside the write set of the task",
            Deviation::Shell { .. } => "not an acceptance command or an inspection command",
            Deviation::Tool { .. } => "not a tool the task was given",
        };
        match said.map(|s| one_line(s, 200)).filter(|s| !s.is_empty()) {
            Some(said) => format!("{base}\nagent said (untrusted): {said}"),
            None => base.to_string(),
        }
    }
}

/// What the gate decided for one action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Allow { by: DecidedBy },
    Refuse { reason: String },
}

fn refuse(reason: impl Into<String>) -> Outcome {
    Outcome::Refuse { reason: reason.into() }
}

/// The `UserAsk` reasons for a user who was not asked or did not answer: they refuse that attempt and are never remembered.
const NOT_ANSWERED: [&str; 2] = ["cancelled", "no one to approve (headless)"];

/// The user, asked through the permission prompt; the main agent has no orchestrator to ask.
pub trait UserAsk: Send + Sync {
    /// `Ok(())`: approved; `Err(reason)`: denied, or nobody to ask (headless).
    fn ask<'a>(&'a self, action: String, why: String) -> BoxFuture<'a, Result<(), String>>;
}

/// Who settles a deviation once the policy checks pass.
#[derive(Clone, Copy)]
enum Who<'a> {
    Orchestrator,
    User(&'a dyn UserAsk),
}

// [SOT:contract:deviation] The pause for an out-of-contract action: budget, lease, judge, orchestrator, grant and log.
pub struct DeviationGate {
    asker: Arc<Asker>,
    mailbox: Mailbox,
    book: Arc<ContractBook>,
    settings: Arc<Settings>,
    leases: Arc<Leases>,
}

impl DeviationGate {
    pub fn new(asker: Arc<Asker>, mailbox: Mailbox, book: Arc<ContractBook>, settings: Arc<Settings>, leases: Arc<Leases>) -> Self {
        Self { asker, mailbox, book, settings, leases }
    }

    /// Adds the agent's grants to the write set of `cx`; a call with no write set stays unrestricted.
    pub fn widen(&self, cx: &mut ToolCx) {
        let (Some(agent), Some(set)) = (cx.agent.as_ref(), cx.write_set.as_ref()) else { return };
        let Some(c) = self.book.get(agent) else { return };
        let mut entries = set.entries.clone();
        entries.extend(c.grants);
        cx.write_set = Some(Arc::new(WriteSet { entries }));
    }

    /// A write outside the write set was refused by the guard. `None`: no contract, keep today's path.
    pub async fn on_write_refused(
        &self,
        cx: &ToolCx,
        tool: &str,
        input: &Value,
        reason: &str,
        said: Option<&str>,
    ) -> Option<Outcome> {
        self.write_refused(cx, tool, input, reason, said, Who::Orchestrator).await
    }

    /// As `on_write_refused` for the main agent, whose deviations ask the user.
    pub async fn on_write_refused_by_user(
        &self,
        cx: &ToolCx,
        tool: &str,
        input: &Value,
        reason: &str,
        said: Option<&str>,
        ask: &dyn UserAsk,
    ) -> Option<Outcome> {
        self.write_refused(cx, tool, input, reason, said, Who::User(ask)).await
    }

    async fn write_refused(
        &self,
        cx: &ToolCx,
        tool: &str,
        input: &Value,
        reason: &str,
        said: Option<&str>,
        who: Who<'_>,
    ) -> Option<Outcome> {
        let said = said.or_else(|| input.get("reason").and_then(Value::as_str));
        let agent = cx.agent.as_ref()?;
        let c = match self.book.lookup(agent) {
            Ok(Some(c)) => c,
            Ok(None) => return None,
            Err(e) => return Some(refuse(e.to_string())),
        };
        let named = reason.strip_prefix(WRITE_REFUSAL)?;
        // the guard text ends in `; next: ...`, which is not part of the path
        let named = named.rsplit_once("; next:").map_or(named, |(path, _)| path);
        let rel = cx.rel(Path::new(named.trim())).filter(|r| r.as_str() != ".")?;
        if c.allows_write(&rel) {
            return Some(Outcome::Allow { by: DecidedBy::Default });
        }
        Some(self.decide(cx, &c, Deviation::Write { rel, tool: tool.to_string() }, said, who).await)
    }

    /// Before the permission check: a tool or shell command the contract does not cover. `None`: no contract.
    pub async fn on_call(&self, cx: &ToolCx, tool: &str, actions: &[Action], said: Option<&str>) -> Option<Outcome> {
        self.call_checked(cx, tool, actions, said, Who::Orchestrator).await
    }

    /// As `on_call` for the main agent, whose deviations ask the user.
    pub async fn on_call_by_user(&self, cx: &ToolCx, tool: &str, actions: &[Action], said: Option<&str>, ask: &dyn UserAsk) -> Option<Outcome> {
        self.call_checked(cx, tool, actions, said, Who::User(ask)).await
    }

    async fn call_checked(&self, cx: &ToolCx, tool: &str, actions: &[Action], said: Option<&str>, who: Who<'_>) -> Option<Outcome> {
        let agent = cx.agent.as_ref()?;
        let c = match self.book.lookup(agent) {
            Ok(Some(c)) => c,
            Ok(None) => return None,
            Err(e) => return Some(refuse(e.to_string())),
        };
        let shell = actions
            .iter()
            .filter(|a| a.kind == ActionKind::Shell)
            .map(|a| a.source_command.clone().or_else(|| a.command.clone()).unwrap_or_else(|| a.display.clone()))
            .find(|command| !c.shell_in_contract(command));
        let deviation = if !c.tools.iter().any(|t| t == tool) {
            Deviation::Tool { name: tool.to_string() }
        } else if let Some(command) = shell {
            Deviation::Shell { command }
        } else {
            return Some(Outcome::Allow { by: DecidedBy::Default });
        };
        Some(self.decide(cx, &c, deviation, said, who).await)
    }

    /// An agent's own request to the orchestrator: no judge step; an approval grants `paths`.
    pub async fn appeal(&self, cx: &ToolCx, subject: &str, body: &str, paths: &[String]) -> Outcome {
        let Some(agent) = cx.agent.as_ref() else { return refuse("no task contract; next: ask the lead to start the task with a contract") };
        let c = match self.book.lookup(agent) {
            Ok(Some(c)) => c,
            Ok(None) => return refuse("no task contract; next: ask the lead to start the task with a contract"),
            Err(e) => return refuse(e.to_string()),
        };
        let policy = self.policy(&c);
        if policy.require_reason == Enforce::Block && !DeviationPolicy::reason_ok(Some(body)) {
            return self.tally(&c, &policy, &format!("appeal {subject}"), true, refuse(NO_REASON_APPEAL)).await;
        }
        let mut rels: Vec<String> = Vec::new();
        for path in paths {
            match grantable(cx, path) {
                Ok(rel) if rels.contains(&rel) => {}
                Ok(rel) => rels.push(rel),
                Err(why) => return refuse(why),
            }
        }
        let outcome = self.appeal_steps(cx, &c, subject, body, rels).await;
        self.tally(&c, &policy, &format!("appeal {subject}"), false, outcome).await
    }

    async fn appeal_steps(&self, cx: &ToolCx, c: &Contract, subject: &str, body: &str, rels: Vec<String>) -> Outcome {
        let agent = &c.agent;
        for rel in &rels {
            if let Err(holder) = self.leases.extend(agent, rel) {
                self.rollback(agent, c);
                return refuse(format!("leased by {}; next: wait for {} to finish or write another file", holder.0, holder.0));
            }
        }
        let detail = json!({ "action": "appeal", "paths": rels, "judge": "none", "has_reason": DeviationPolicy::reason_ok(Some(body)) });
        let outcome = self.ask(cx, self.message(c, subject.to_string(), body.to_string(), detail, true)).await.0;
        match &outcome {
            Outcome::Allow { .. } => rels.iter().for_each(|rel| self.book.grant(agent, rel)),
            Outcome::Refuse { .. } if !rels.is_empty() => self.rollback(agent, c),
            Outcome::Refuse { .. } => {}
        }
        outcome
    }

    /// The policy in force for the agent: its contract's, else the orchestrator's.
    fn policy(&self, c: &Contract) -> DeviationPolicy {
        c.deviation.unwrap_or_else(|| super::main_policy(&self.settings))
    }

    /// The reason rule, then the steps; any refusal counts as unapproved and may stop or kill the agent.
    async fn decide(&self, cx: &ToolCx, c: &Contract, dev: Deviation, said: Option<&str>, who: Who<'_>) -> Outcome {
        let policy = self.policy(c);
        let no_reason = policy.require_reason == Enforce::Block && !DeviationPolicy::reason_ok(said);
        let outcome = if no_reason { refuse(NO_REASON) } else { self.steps(cx, c, &dev, said, who).await };
        self.tally(c, &policy, &dev.action(), no_reason, outcome).await
    }

    // [SOT:contract:stop] A refusal counts as unapproved; at `stop_after` the agent is stopped or killed.
    async fn tally(&self, c: &Contract, policy: &DeviationPolicy, what: &str, no_reason: bool, outcome: Outcome) -> Outcome {
        let Outcome::Refuse { reason } = &outcome else { return outcome };
        if reason == "cancelled" || reason == CANCELLED {
            return outcome;
        }
        let n = self.book.note_unapproved(&c.agent, what, no_reason);
        if policy.on_unapproved == OnUnapproved::Refuse || n < policy.stop_after {
            return outcome;
        }
        let kill = policy.on_unapproved == OnUnapproved::Kill;
        let list: Vec<String> = self.book.unapproved(&c.agent).into_iter().map(|u| u.what).collect();
        let halt = Halt { why: format!("{n} unapproved deviations: {}", one_line(&list.join("; "), 300)), kill };
        if n == policy.stop_after {
            self.notify_halt(c, &halt, n).await;
        }
        self.book.set_halt(&c.agent, halt.clone());
        refuse(format!("{}; last refusal: {reason}", halt.summary()))
    }

    /// A non-blocking `stop` row to the orchestrator; a failure to post is not a failure of the halt.
    async fn notify_halt(&self, c: &Contract, halt: &Halt, n: u32) {
        let verb = if halt.kill { "killed" } else { "stopped" };
        let new = NewMessage {
            session: c.session.clone(),
            from: c.agent.clone(),
            to: Addr::Orchestrator,
            kind: MessageKind::Stop,
            task: c.task.clone(),
            subject: format!("{} {verb} after {n} unapproved deviations", c.agent.0),
            body: halt.why.clone(),
            detail: Some(json!({ "action": verb, "count": n })),
            blocking: false,
        };
        let mailbox = self.mailbox.clone();
        let _ = tokio::task::spawn_blocking(move || mailbox.post(new)).await;
    }

    /// Refused list, budget, lease, judge, orchestrator, in that order; a write that is allowed is granted.
    async fn steps(&self, cx: &ToolCx, c: &Contract, dev: &Deviation, said: Option<&str>, who: Who<'_>) -> Outcome {
        let key = dev.key();
        if let Some(reason) = self.book.refused(&c.agent, &key) {
            return refuse(format!("already refused: {reason}; do not ask again: finish what your write set allows and say in your summary what you could not do"));
        }
        let cfg = &self.settings.workflow.agents;
        if self.book.bump_deviations(&c.agent) > cfg.max_deviations_per_agent {
            return refuse(format!("deviation budget used ({}); next: finish what your write set allows and say what you could not do", cfg.max_deviations_per_agent));
        }
        // The main agent holds no lease: its write set is the guard's, not the lease table's.
        let leased = matches!(who, Who::Orchestrator);
        if leased
            && let Some(rel) = dev.rel()
            && let Err(holder) = self.leases.extend(&c.agent, rel)
        {
            return refuse(format!("leased by {}; next: wait for {} to finish or write another file", holder.0, holder.0));
        }
        let (outcome, denial) = self.settle(cx, c, dev, said, who).await;
        if let Some(reason) = denial {
            self.book.note_refused(&c.agent, &key, &reason);
        }
        match (&outcome, dev.rel()) {
            (Outcome::Allow { .. }, Some(rel)) => self.book.grant(&c.agent, rel),
            (Outcome::Refuse { .. }, Some(_)) if leased => self.rollback(&c.agent, c),
            _ => {}
        }
        outcome
    }

    /// The user for the main agent; else the judge when it is on and can answer, then the orchestrator; with the reason to remember when it is a real denial.
    async fn settle(&self, cx: &ToolCx, c: &Contract, dev: &Deviation, said: Option<&str>, who: Who<'_>) -> (Outcome, Option<String>) {
        if let Who::User(ask) = who {
            return match ask.ask(dev.action(), dev.why(said)).await {
                Ok(()) => (Outcome::Allow { by: DecidedBy::User }, None),
                Err(reason) => {
                    let explicit = !NOT_ANSWERED.contains(&reason.as_str());
                    (refuse(reason.clone()), explicit.then_some(reason))
                }
            };
        }
        let mut note = "none";
        if self.settings.workflow.agents.deviation_judge && self.asker.available() {
            match self.judge(c, dev, said).await.map(|a| (self.counts(&a), a.decoded)) {
                Some((true, Decoded::Noul(true))) => return (self.judged(c, dev, said, Decision::Approve, "within the intent of the task").await, None),
                Some((_, Decoded::Noul(false))) => {
                    let base = "the judge found this outside the intent of the task";
                    let text = format!("{base}{}", appeal_hint(c));
                    let outcome = self.judged(c, dev, said, Decision::Deny, &text).await;
                    let logged = matches!(&outcome, Outcome::Refuse { reason } if *reason == text);
                    return (outcome, logged.then(|| base.to_string()));
                }
                Some((_, Decoded::Noul(true))) => note = "yes-not-remote",
                _ => note = "unknown",
            }
        }
        self.ask(cx, self.deviation_message(c, dev, said, note, true)).await
    }

    /// One `Use::Deviation` question; `None` when the judge thread panicked or answered nothing.
    async fn judge(&self, c: &Contract, dev: &Deviation, said: Option<&str>) -> Option<Answer> {
        let asker = self.asker.clone();
        let card = build_card(asker.counter(), c, &dev.action(), said);
        tokio::task::spawn_blocking(move || asker.ask(Use::Deviation, &card, &[question()]).into_iter().next())
            .await
            .ok()
            .flatten()
    }

    /// Whether a yes from this answer's tier may allow alone.
    fn counts(&self, answer: &Answer) -> bool {
        match self.settings.workflow.agents.deviation_auto_allow.as_str() {
            "any" => true,
            "remote" => self.asker.judge_status().remote.is_some_and(|(_, model)| model == answer.checkpoint),
            _ => false,
        }
    }

    /// Logs a decision the judge made alone (a non-blocking row, then its answer); a log failure refuses.
    async fn judged(&self, c: &Contract, dev: &Deviation, said: Option<&str>, decision: Decision, text: &str) -> Outcome {
        let new = self.deviation_message(c, dev, said, "decided", false);
        let (mailbox, text_owned) = (self.mailbox.clone(), text.to_string());
        let logged = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let id = mailbox.post(new).map_err(|e| e.to_string())?;
            mailbox.answer(id, decision, &text_owned, DecidedBy::Judge).map_err(|e| e.to_string())?;
            Ok(())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match (logged, decision) {
            (Err(e), _) => refuse(format!("deviation log: {e}")),
            (Ok(()), Decision::Approve) => Outcome::Allow { by: DecidedBy::Judge },
            (Ok(()), _) => refuse(text),
        }
    }

    /// The blocking message to the orchestrator and what its answer, default or cancel means.
    async fn ask(&self, cx: &ToolCx, new: NewMessage) -> (Outcome, Option<String>) {
        let mut cancel = cx.cancel.clone();
        match self.mailbox.ask(new, (Decision::Deny, NO_DECISION.into()), &mut cancel).await {
            Ok(Reply::Answered { decision: Decision::Approve, by, .. }) => (Outcome::Allow { by }, None),
            Ok(Reply::Answered { decision: Decision::Adjust, text, .. }) => (refuse(format!("orchestrator: {text}")), None),
            Ok(Reply::Answered { decision: Decision::Deny, text, by }) => {
                let reason = if text.is_empty() { format!("denied by the {}", by.as_str()) } else { format!("denied by the {}: {text}", by.as_str()) };
                (refuse(format!("{reason}; next: choose another step inside your write set")), Some(reason))
            }
            Ok(Reply::Answered { .. }) => (refuse("denied; next: choose another step inside your write set"), None),
            Ok(Reply::Defaulted { .. }) => (refuse(NO_DECISION), None),
            Ok(Reply::Cancelled) => (refuse(CANCELLED), None),
            Err(e) => (refuse(format!("mailbox: {e}")), None),
        }
    }

    /// Hands the agent's lease back to its contract (write set and grants), dropping a lease just taken.
    fn rollback(&self, agent: &AgentId, c: &Contract) {
        let now = self.book.get(agent).unwrap_or_else(|| c.clone());
        let _ = self.leases.try_acquire(agent, &now.write_lease());
    }

    /// The deviation as a message: `note` says what the judge made of it.
    fn deviation_message(&self, c: &Contract, dev: &Deviation, said: Option<&str>, note: &str, blocking: bool) -> NewMessage {
        let subject = one_line(&format!("wants to {} {}", dev.verb(), dev.target()), SUBJECT_CUT);
        let detail = json!({ "action": dev.action(), "paths": dev.rel().into_iter().collect::<Vec<_>>(), "judge": note, "has_reason": DeviationPolicy::reason_ok(said) });
        self.message(c, subject, dev.why(said), detail, blocking)
    }

    fn message(&self, c: &Contract, subject: String, body: String, detail: Value, blocking: bool) -> NewMessage {
        NewMessage {
            session: c.session.clone(),
            from: c.agent.clone(),
            to: Addr::Orchestrator,
            kind: MessageKind::Deviation,
            task: c.task.clone(),
            subject,
            body,
            detail: Some(detail),
            blocking,
        }
    }
}

fn appeal_hint(c: &Contract) -> &'static str {
    if c.tools.iter().any(|t| t == "message") { "; to appeal, send a message with kind = deviation" } else { "" }
}

/// The project-relative file a grant may name: never a folder, never outside the project.
fn grantable(cx: &ToolCx, path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() || path.ends_with('/') || path.ends_with('\\') || cx.resolve(path).is_dir() {
        return Err(format!("only exact files can be granted: {path}"));
    }
    cx.rel(&cx.resolve(path)).filter(|r| r.as_str() != ".").ok_or_else(|| format!("outside the project: {path}"))
}
