//! The agent mailbox: durable, typed messages between subagents and the orchestrator (ADR 0015).

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::types::Value;
use teff_store::{Db, now_ms};
use tokio::sync::Notify;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

use crate::config::AgentsCfg;
use crate::engine::EngineBuilder;
use crate::protocol::{AgentId, DecidedBy, Decision, Event, MessageInfo, MessageKind, MessageStatus, SessionId, TaskId};
use crate::session::Prepared;

mod reply_cmd;
mod store;
mod wait;

const SUBJECT_MAX: usize = 120;
const BODY_MAX: usize = 2_000;
const DETAIL_MAX: usize = 4_000;
const ORCHESTRATOR: &str = "orchestrator";

/// What a timed-out question is told to do.
pub const QUESTION_DEFAULT: &str = "no answer; continue with your best judgement and state the assumption";
/// What a timed-out deviation or override request is told.
pub const DENY_DEFAULT: &str = "no answer in time; denied; next: ask again with a shorter question or stop";

/// Who a message is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Addr {
    Orchestrator,
    Agent(AgentId),
}

impl Addr {
    /// The stored name: `orchestrator` or the agent id.
    pub fn name(&self) -> String {
        match self {
            Addr::Orchestrator => ORCHESTRATOR.into(),
            Addr::Agent(a) => a.0.clone(),
        }
    }

    pub fn parse(name: &str) -> Self {
        if name == ORCHESTRATOR { Addr::Orchestrator } else { Addr::Agent(AgentId(name.into())) }
    }
}

#[derive(Clone, Debug)]
pub struct NewMessage {
    pub session: SessionId,
    pub from: AgentId,
    pub to: Addr,
    pub kind: MessageKind,
    pub task: Option<TaskId>,
    pub subject: String,
    pub body: String,
    pub detail: Option<serde_json::Value>,
    pub blocking: bool,
}

/// One stored message, every column typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub session: SessionId,
    pub from: AgentId,
    pub to: Addr,
    pub kind: MessageKind,
    pub task: Option<TaskId>,
    pub subject: String,
    pub body: String,
    /// The JSON text as stored; cut and marked `...` when it was over the limit.
    pub detail: Option<String>,
    pub blocking: bool,
    pub status: MessageStatus,
    pub decision: Option<Decision>,
    pub answer: Option<String>,
    pub decided_by: Option<DecidedBy>,
    pub default_applied: bool,
    pub created_ms: i64,
    pub due_ms: Option<i64>,
    pub answered_ms: Option<i64>,
}

impl Message {
    pub fn info(&self) -> MessageInfo {
        MessageInfo {
            id: self.id,
            from: self.from.clone(),
            to: self.to.name(),
            kind: self.kind,
            task: self.task.clone(),
            subject: self.subject.clone(),
            blocking: self.blocking,
            status: self.status,
            decision: self.decision,
            decided_by: self.decided_by,
            default_applied: self.default_applied,
            due_ms: self.due_ms,
        }
    }
}

/// How an `ask` ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Answered { decision: Decision, text: String, by: DecidedBy },
    Defaulted { decision: Decision, text: String },
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PostError {
    #[error("message limit reached: an agent may post {limit} messages per session")]
    Full { limit: u32 },
    #[error("invalid message: {0}")]
    Invalid(&'static str),
    #[error("mailbox store: {0}")]
    Store(String),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    #[error("no such message")]
    NoSuchMessage,
    #[error("the message is already {}", .0.as_str())]
    NotOpen(MessageStatus),
    #[error("this kind of message takes no answer")]
    NotAnswerable,
    #[error("{0}")]
    BadDecision(&'static str),
}

/// Receives the event of every post and state change.
pub trait MailSink: Send + Sync {
    fn event(&self, ev: Event);
}

/// Says whether something can answer a session's blocking messages.
pub trait Responders: Send + Sync {
    fn available(&self, session: &SessionId) -> bool;
}

/// Sends mailbox events to the front end's channel.
pub struct EventSink {
    events: Sender<Event>,
}

impl EventSink {
    pub fn new(events: Sender<Event>) -> Self {
        Self { events }
    }
}

impl MailSink for EventSink {
    fn event(&self, ev: Event) {
        match self.events.try_send(ev) {
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(ev)) => {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let events = self.events.clone();
                    rt.spawn(async move {
                        let _ = events.send(ev).await;
                    });
                }
            }
        }
    }
}

struct Inner {
    db: Arc<Db>,
    cfg: AgentsCfg,
    changed: Notify,
    sink: Mutex<Option<Arc<dyn MailSink>>>,
    probes: Mutex<Vec<Arc<dyn Responders>>>,
    interactive: AtomicBool,
    /// Sessions whose rows left open by an earlier process are already expired.
    swept: Mutex<HashSet<String>>,
    seen: Mutex<HashSet<i64>>,
}

// [SOT:mail:box] The mailbox: post, answer (first answer wins), reads, cancel and the open-message notifications.
#[derive(Clone)]
pub struct Mailbox {
    inner: Arc<Inner>,
}

impl Mailbox {
    /// Opens the mailbox; a session's rows left open by an earlier process are expired the first time it is handled.
    pub fn new(db: Arc<Db>, cfg: AgentsCfg) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                cfg,
                changed: Notify::new(),
                sink: Mutex::new(None),
                probes: Mutex::new(Vec::new()),
                interactive: AtomicBool::new(false),
                swept: Mutex::new(HashSet::new()),
                seen: Mutex::new(HashSet::new()),
            }),
        }
    }

    pub fn set_sink(&self, sink: Arc<dyn MailSink>) {
        *lock(&self.inner.sink) = Some(sink);
    }

    pub fn add_responders(&self, probe: Arc<dyn Responders>) {
        lock(&self.inner.probes).push(probe);
    }

    /// False in headless runs.
    pub fn set_interactive(&self, yes: bool) {
        self.inner.interactive.store(yes, Ordering::SeqCst);
    }

    /// True when a front end or a probe can answer this session's blocking messages.
    pub fn has_responder(&self, session: &SessionId) -> bool {
        if self.inner.interactive.load(Ordering::SeqCst) {
            return true;
        }
        let probes: Vec<Arc<dyn Responders>> = lock(&self.inner.probes).clone();
        probes.iter().any(|p| p.available(session))
    }

    /// Stores one message and announces it; never waits.
    pub fn post(&self, new: NewMessage) -> Result<i64, PostError> {
        let subject: String = new.subject.trim().chars().take(SUBJECT_MAX).collect();
        if subject.is_empty() {
            return Err(PostError::Invalid("subject"));
        }
        let record = matches!(new.kind, MessageKind::Redirect | MessageKind::Stop);
        if new.blocking && (record || new.kind == MessageKind::Progress) {
            return Err(PostError::Invalid("blocking"));
        }
        self.expire_left_open(&new.session);
        let now = now_ms();
        let fresh = store::Fresh {
            session: new.session.0,
            from: new.from.0,
            to: new.to.name(),
            kind: new.kind,
            task: new.task.map(|t| t.0),
            subject,
            body: new.body.chars().take(BODY_MAX).collect(),
            detail: new.detail.map(|d| cut_bytes(&d.to_string(), DETAIL_MAX)),
            blocking: new.blocking,
            due_ms: new.blocking.then(|| now + i64::from(self.inner.cfg.message_timeout_s) * 1000),
            now,
            record,
            cap: (!record).then_some(self.inner.cfg.max_messages_per_agent),
        };
        let id = match store::insert(&self.inner.db, fresh) {
            Ok(Ok(id)) => id,
            Ok(Err(limit)) => return Err(PostError::Full { limit }),
            Err(e) => return Err(PostError::Store(e.to_string())),
        };
        if let Some(message) = self.get(id) {
            self.announce(&message);
            let sink = lock(&self.inner.sink).clone();
            if let (true, Some(until_ms), Some(sink)) = (message.blocking, message.due_ms, sink) {
                sink.event(Event::ReplyDeadline { id: id.to_string(), until_ms });
            }
        }
        Ok(id)
    }

    /// The first answer wins, whoever sends it.
    pub fn answer(&self, id: i64, decision: Decision, text: &str, by: DecidedBy) -> Result<Message, AnswerError> {
        const STORE: AnswerError = AnswerError::BadDecision("the message store failed; try again");
        let message = store::get(&self.inner.db, id).map_err(|_| STORE)?.ok_or(AnswerError::NoSuchMessage)?;
        let has_text = !text.trim().is_empty();
        let allowed = match message.kind {
            MessageKind::Question if decision == Decision::Answer && has_text => Ok(()),
            MessageKind::Question => Err("a question takes answer; next: answer with one of them"),
            MessageKind::Deviation => match decision {
                Decision::Approve | Decision::Deny => Ok(()),
                Decision::Adjust if has_text => Ok(()),
                _ => Err("a deviation takes approve or deny or adjust; next: answer with one of them"),
            },
            MessageKind::NeedsOverride => match decision {
                Decision::Deny => Ok(()),
                Decision::Answer if has_text => Ok(()),
                _ => Err("an override request takes answer or deny; next: answer with one of them"),
            },
            MessageKind::Progress | MessageKind::Redirect | MessageKind::Stop => return Err(AnswerError::NotAnswerable),
        };
        if message.status != MessageStatus::Open {
            return Err(AnswerError::NotOpen(message.status));
        }
        allowed.map_err(AnswerError::BadDecision)?;
        let stored = has_text.then(|| text.to_string());
        let won = store::answer(&self.inner.db, id, decision, stored, by, now_ms()).map_err(|_| STORE)?;
        let now = store::get(&self.inner.db, id).map_err(|_| STORE)?.ok_or(AnswerError::NoSuchMessage)?;
        if !won {
            return Err(AnswerError::NotOpen(now.status));
        }
        self.announce(&now);
        Ok(now)
    }

    /// Open messages of the session, oldest first.
    pub fn open(&self, session: &SessionId) -> Vec<Message> {
        self.expire_left_open(session);
        self.list("WHERE session_id = ?1 AND status = 'open' ORDER BY id ASC", vec![Value::Text(session.0.clone())])
    }

    /// Open blocking messages for the orchestrator that `mark_seen` has not seen.
    pub fn open_blocking_unseen(&self, session: &SessionId) -> Vec<Message> {
        self.expire_left_open(session);
        let seen = lock(&self.inner.seen).clone();
        let mut rows = self.list(
            "WHERE session_id = ?1 AND status = 'open' AND blocking = 1 AND to_agent = 'orchestrator' ORDER BY id ASC",
            vec![Value::Text(session.0.clone())],
        );
        rows.retain(|m| !seen.contains(&m.id));
        rows
    }

    /// In memory only.
    pub fn mark_seen(&self, ids: &[i64]) {
        lock(&self.inner.seen).extend(ids.iter().copied());
    }

    /// The newest messages of the session, newest first.
    pub fn recent(&self, session: &SessionId, limit: usize) -> Vec<Message> {
        self.expire_left_open(session);
        self.list("WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2", vec![Value::Text(session.0.clone()), Value::Integer(limit as i64)])
    }

    pub fn get(&self, id: i64) -> Option<Message> {
        store::get(&self.inner.db, id).ok().flatten()
    }

    /// Cancels every open message from or to the agent in the agent's own session and wakes its waiters.
    pub fn cancel_agent(&self, agent: &AgentId) -> usize {
        let ids = store::cancel_agent(&self.inner.db, &agent.0, now_ms()).unwrap_or_default();
        for id in &ids {
            if let Some(message) = self.get(*id) {
                self.announce(&message);
            }
        }
        ids.len()
    }

    fn list(&self, tail: &'static str, args: Vec<Value>) -> Vec<Message> {
        store::select(&self.inner.db, tail, args).unwrap_or_default()
    }

    /// Wakes the waiters and tells the sink.
    fn announce(&self, message: &Message) {
        let sink = lock(&self.inner.sink).clone();
        if let Some(sink) = sink {
            sink.event(Event::AgentMessage { message: message.info() });
        }
        self.inner.changed.notify_waiters();
    }

    /// Expires an open row with a default; false when it was no longer open.
    fn settle(&self, id: i64, decision: Option<Decision>, text: Option<String>) -> Result<bool, PostError> {
        let won = store::settle_default(&self.inner.db, id, decision, text, now_ms()).map_err(|e| PostError::Store(e.to_string()))?;
        if won && let Some(message) = self.get(id) {
            self.announce(&message);
        }
        Ok(won)
    }

    fn cancel_one(&self, id: i64) -> Result<bool, PostError> {
        let won = store::cancel(&self.inner.db, id, now_ms()).map_err(|e| PostError::Store(e.to_string()))?;
        if won && let Some(message) = self.get(id) {
            self.announce(&message);
        }
        Ok(won)
    }

    /// Expires the session's rows left open by an earlier process, once, before this mailbox handles the session.
    fn expire_left_open(&self, session: &SessionId) {
        let mut swept = lock(&self.inner.swept);
        if !swept.insert(session.0.clone()) {
            return;
        }
        for message in self.list("WHERE status = 'open' AND session_id = ?1 ORDER BY id ASC", vec![Value::Text(session.0.clone())]) {
            let (decision, text) = default_for(message.kind).unzip();
            let _ = self.settle(message.id, decision, text.map(String::from));
        }
    }
}

/// The default a sweep records: a question continues with a stated assumption, a request is denied.
pub(crate) fn default_for(kind: MessageKind) -> Option<(Decision, &'static str)> {
    match kind {
        MessageKind::Question => Some((Decision::Answer, QUESTION_DEFAULT)),
        MessageKind::Deviation | MessageKind::NeedsOverride => Some((Decision::Deny, DENY_DEFAULT)),
        MessageKind::Progress | MessageKind::Redirect | MessageKind::Stop => None,
    }
}

fn cut_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max - 3;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Builds the mailbox over the session's store and puts it in the engine's slots.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let Some(db) = b.db().cloned() else { return };
    b.put(Arc::new(Mailbox::new(db, p.settings.workflow.agents.clone())));
    reply_cmd::register(b);
}
