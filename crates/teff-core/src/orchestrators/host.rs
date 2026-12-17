//! The host: the orchestrator slots of a run, which one is current, the handoff in progress,
//! and the operations on them. [SOT:orchestrators:host] one current slot, the rest stopped or expiring.

use std::future::poll_fn;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::{Duration, SystemTime};

use teff_provider::{Image, Message};
use teff_store::{Library, ProjectRef};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{Clock, verify};
use crate::config::{self, rules};
use crate::context::rfc3339;
use crate::engine::{Runtime, SessionState, Shared, TurnTask};
use crate::hooks::HookEvent;
use crate::protocol::{
    AgentId, Event, OrchestratorInfo, OrchestratorState, OutputStyle, Role, SessionId, TextKind,
};

/// How long the stop procedure waits for a cancelled turn before it aborts the task.
const STOP_WAIT: Duration = Duration::from_secs(10);
const DEFAULT_TTL: Duration = Duration::from_secs(30 * 60);

pub(crate) struct Slot {
    pub agent: AgentId,
    pub n: u32,
    pub session: SessionId,
    pub style: OutputStyle,
    /// `None` while a turn or the verification owns it, and once the slot expired.
    pub state: Option<SessionState>,
    pub running: Option<TurnTask>,
    pub cancel: Arc<watch::Sender<bool>>,
    pub queued: Option<(String, Vec<Image>)>,
    pub status: OrchestratorState,
    pub current: Arc<AtomicBool>,
    pub started: SystemTime,
    pub stopped_at: Option<SystemTime>,
    pub expired_at: Option<SystemTime>,
}

/// What a slot's turns need from the engine: its name, cancel channel and current flag.
#[derive(Clone)]
pub(crate) struct SlotIo {
    pub agent: AgentId,
    pub cancel: Arc<watch::Sender<bool>>,
    pub current: Arc<AtomicBool>,
}

impl Slot {
    fn new(n: u32, session: SessionId, style: OutputStyle, status: OrchestratorState, now: SystemTime) -> Slot {
        let (cancel, _) = watch::channel(false);
        Slot {
            agent: AgentId(format!("orchestrator-{n}")),
            n,
            session,
            style,
            state: None,
            running: None,
            cancel: Arc::new(cancel),
            queued: None,
            status,
            current: Arc::new(AtomicBool::new(false)),
            started: now,
            stopped_at: None,
            expired_at: None,
        }
    }

    pub fn link(&self) -> SlotIo {
        SlotIo { agent: self.agent.clone(), cancel: self.cancel.clone(), current: self.current.clone() }
    }
}

/// A handoff in progress: first the document is written, then the new session is verified.
pub(crate) struct Handoff {
    pub from: AgentId,
    pub to: AgentId,
    pub n: u32,
    pub task: JoinHandle<StepOut>,
    /// A `/handoff`: the document only, no new orchestrator.
    pub plain: bool,
}

pub(crate) enum StepOut {
    Doc(Result<PathBuf, String>),
    /// The end of a `/handoff`: the finding or the error to show.
    Plain(Result<String, String>),
    Probe { state: Box<SessionState>, result: Result<String, String> },
    Lost(String),
}

/// A slot being stopped off the op loop; when its task ends, `to` becomes the current slot.
pub(crate) struct Stopping {
    pub from: AgentId,
    pub to: AgentId,
    pub task: JoinHandle<Option<SessionState>>,
}

pub(crate) struct Host {
    pub slots: Vec<Slot>,
    pub current: usize,
    pub handoff: Option<Handoff>,
    pub stopping: Option<Stopping>,
    project: ProjectRef,
}

impl Host {
    pub fn new(state: SessionState) -> Host {
        let mut first = Slot::new(1, state.session.clone(), state.style, OrchestratorState::Working, SystemTime::now());
        first.current.store(true, Ordering::SeqCst);
        let project = state.project.clone();
        first.state = Some(state);
        Host { slots: vec![first], current: 0, handoff: None, stopping: None, project }
    }

    pub fn cur(&self) -> &Slot {
        &self.slots[self.current]
    }

    pub fn cur_mut(&mut self) -> &mut Slot {
        &mut self.slots[self.current]
    }

    pub fn any_running(&self) -> bool {
        self.slots.iter().any(|s| s.running.is_some())
    }

    pub fn cancel_all(&self) {
        for slot in &self.slots {
            slot.cancel.send_replace(true);
        }
    }

    /// Takes the session and style the current slot's state holds (`/clear`, `/resume`).
    pub fn sync_current(&mut self) {
        let slot = &mut self.slots[self.current];
        if let Some(st) = &slot.state {
            slot.session = st.session.clone();
            slot.style = st.style;
        }
    }

    fn find(&self, agent: &AgentId) -> Option<usize> {
        self.slots.iter().position(|s| s.agent == *agent)
    }

    fn infos(&self, ttl: Duration) -> Vec<OrchestratorInfo> {
        self.slots
            .iter()
            .map(|s| OrchestratorInfo {
                agent: s.agent.clone(),
                n: s.n,
                session: s.session.clone(),
                state: s.status,
                started: rfc3339(s.started),
                stopped: s.stopped_at.map(rfc3339),
                expires: match s.status {
                    OrchestratorState::Stopped => s.stopped_at.map(|t| rfc3339(t + ttl)),
                    OrchestratorState::Expired => s.expired_at.map(rfc3339),
                    _ => None,
                },
            })
            .collect()
    }
}

/// The next finished turn among the slots' tasks, with its slot index. Never completes when none runs.
pub(crate) async fn next_finished(
    slots: &mut [Slot],
) -> (usize, Result<SessionState, tokio::task::JoinError>) {
    poll_fn(|cx| {
        for (i, slot) in slots.iter_mut().enumerate() {
            if let Some(task) = slot.running.as_mut()
                && let Poll::Ready(joined) = Pin::new(task).poll(cx)
            {
                return Poll::Ready((i, joined));
            }
        }
        Poll::Pending
    })
    .await
}

/// The next stage result of the handoff in progress; never completes without one.
pub(crate) async fn next_step(handoff: &mut Option<Handoff>) -> StepOut {
    match handoff.as_mut() {
        Some(h) => match (&mut h.task).await {
            Ok(step) => step,
            Err(e) => StepOut::Lost(e.to_string()),
        },
        None => std::future::pending().await,
    }
}

/// The stopped slot's turn state once its stop task ends; never completes while none runs.
pub(crate) async fn next_stop(stopping: &mut Option<Stopping>) -> Option<SessionState> {
    match stopping.as_mut() {
        Some(s) => (&mut s.task).await.unwrap_or(None),
        None => std::future::pending().await,
    }
}

pub(crate) fn is_host_command(name: &str) -> bool {
    matches!(name, "handoff" | "handoff-next" | "orchestrator" | "orchestrator-kill")
}

fn state_word(state: OrchestratorState) -> &'static str {
    match state {
        OrchestratorState::Working => "working",
        OrchestratorState::Verifying => "verifying",
        OrchestratorState::HandingOff => "handing-off",
        OrchestratorState::Stopped => "stopped",
        OrchestratorState::Expired => "expired",
    }
}

/// `2` or `orchestrator-2`.
fn parse_n(args: &str) -> Option<u32> {
    args.trim().trim_start_matches("orchestrator-").parse().ok()
}

fn clock_of(t: SystemTime) -> String {
    let ms = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    crate::when::clock(ms, crate::when::offset_at(ms))
}

fn minutes(d: Duration) -> u64 {
    d.as_secs().div_ceil(60)
}

/// The message that opens the new session: its place, then the handoff document.
fn seed(n: u32, from: u32, document: &str) -> String {
    format!(
        "You are orchestrator-{n} and take over from orchestrator-{from}. The handoff follows; \
         downstream agents keep running and their results reach you with your next turn.\n\n{document}"
    )
}

fn candidate_lines(host: &Host) -> Vec<String> {
    let mut lines = vec!["/orchestrator-kill n removes one of:".to_owned()];
    for s in host.slots.iter().filter(|s| s.agent != host.cur().agent) {
        lines.push(format!("{}  {}", s.n, state_word(s.status)));
    }
    if lines.len() == 1 {
        lines.push("none: only the current orchestrator exists".to_owned());
    }
    lines
}

fn open_library(shared: &Shared) -> Result<Library, String> {
    let home = shared
        .folder
        .parent()
        .and_then(Path::parent)
        .map(config::TeffHome::at)
        .ok_or_else(|| format!("no teff home above {}", shared.folder.display()))?;
    Library::open(&home).map_err(|e| e.to_string())
}

impl Runtime {
    pub(crate) fn expiry_interval(&self) -> tokio::time::Interval {
        let every = self.shared().get::<Clock>().map_or(Duration::from_secs(60), |c| c.every);
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval
    }

    fn now(&self) -> SystemTime {
        self.shared().get::<Clock>().map_or_else(SystemTime::now, |c| (c.now)())
    }

    /// `orchestrators.ttl` as set now, and its text.
    fn ttl(&self) -> (Duration, String) {
        let text = self.shared().settings.config.orchestrators.ttl.clone();
        let ttl = rules::duration_ms(&text).map_or(DEFAULT_TTL, Duration::from_millis);
        (ttl, text)
    }

    /// Not an `async fn`: the future must not hold `&Host`, which is not `Sync`.
    pub(crate) fn emit_orchestrators(&self, host: &Host) -> impl Future<Output = ()> {
        let list = host.infos(self.ttl().0);
        self.emit(Event::Orchestrators { list, current: host.cur().agent.clone() })
    }

    async fn error(&self, message: String) {
        self.emit(Event::Error { message }).await;
    }

    async fn say(&self, lines: Vec<String>) {
        for text in lines {
            self.emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
        }
    }

    /// The host command `name` stands for (itself, an alias or a unique prefix), if it is one.
    pub(crate) fn host_name(&self, name: &str) -> Option<String> {
        // A wrapper around the registry may not forward `canonical`, so the registry in the slots answers too.
        let from_registry = || {
            let registry = self.shared().get::<crate::commands::Registry>()?;
            let command = registry.resolve(name).ok()?;
            Some(command.spec().name.clone())
        };
        let full = self.built.commands.as_ref().and_then(|c| c.canonical(name)).or_else(from_registry).unwrap_or_else(|| name.to_owned());
        // A writer that needs the command context stays a command.
        let beside = || self.shared().get::<crate::commands::HandoffSlot>().is_some_and(|slot| slot.0.beside_the_loop());
        (is_host_command(&full) && (full != "handoff" || beside())).then_some(full)
    }

    /// `/handoff-next`, `/orchestrator` and `/orchestrator-kill`, at once. True: a switch began.
    pub(crate) async fn host_command(&mut self, host: &mut Host, name: &str, args: &str) -> bool {
        let args = args.trim();
        match name {
            "handoff" => {
                self.start_plain_handoff(host, (!args.is_empty()).then(|| args.to_owned())).await;
                false
            }
            "handoff-next" => {
                self.start_handoff(host, (!args.is_empty()).then(|| args.to_owned())).await;
                false
            }
            "orchestrator" if args.is_empty() => {
                let lines = self.list_lines(host);
                self.say(lines).await;
                false
            }
            "orchestrator-kill" if args.is_empty() => {
                self.say(candidate_lines(host)).await;
                false
            }
            _ => match parse_n(args) {
                Some(n) => {
                    let agent = AgentId(format!("orchestrator-{n}"));
                    if name == "orchestrator" {
                        self.switch_to(host, &agent).await
                    } else {
                        self.kill(host, &agent).await;
                        false
                    }
                }
                None => {
                    self.error(format!("/{name} takes an orchestrator number, not `{args}`")).await;
                    false
                }
            },
        }
    }

    fn list_lines(&self, host: &Host) -> Vec<String> {
        let (now, ttl) = (self.now(), self.ttl().0);
        host
            .slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let left = match (s.status, s.stopped_at) {
                    (OrchestratorState::Stopped, Some(t)) => {
                        format!("{}m", minutes((t + ttl).duration_since(now).unwrap_or(Duration::ZERO)))
                    }
                    (OrchestratorState::Expired, _) => "expired".to_owned(),
                    _ => "-".to_owned(),
                };
                let mark = if i == host.current { " (current)" } else { "" };
                format!(
                    "{}  {}{mark}  {}  {}  {left}",
                    s.n,
                    state_word(s.status),
                    clock_of(s.started),
                    s.stopped_at.map_or_else(|| "-".to_owned(), clock_of),
                )
            })
            .collect()
    }

    /// Writes the handoff document in the background while the current slot keeps working.
    pub(crate) async fn start_handoff(&mut self, host: &mut Host, note: Option<String>) {
        if host.handoff.is_some() {
            self.error("a handoff is already in progress".into()).await;
            return;
        }
        if host.stopping.is_some() {
            self.error("a switch is in progress; hand off when it ends".into()).await;
            return;
        }
        let n = host.slots.iter().map(|s| s.n).max().unwrap_or(0) + 1;
        let cur = host.cur_mut();
        if cur.session.0.is_empty() || cur.status != OrchestratorState::Working {
            self.error(format!("{} has no session to hand off", cur.agent.0)).await;
            return;
        }
        cur.status = OrchestratorState::HandingOff;
        let (shared, session, from) = (self.shared().clone(), cur.session.clone(), cur.agent.clone());
        let events = self.events.clone();
        let task = tokio::spawn(async move {
            let doc = crate::lifecycle::HandoffWriter::document(&shared, &session, note.as_deref(), &events).await;
            StepOut::Doc(doc)
        });
        host.handoff = Some(Handoff { from, to: AgentId(format!("orchestrator-{n}")), n, task, plain: false });
        self.emit_orchestrators(host).await;
    }

    // `/handoff` writes the document in a task beside the loop; `Op::Interrupt` stops it.
    async fn start_plain_handoff(&mut self, host: &mut Host, note: Option<String>) {
        if host.handoff.is_some() {
            self.error("A handoff is running; wait for it, or press ctrl+c to stop it".into()).await;
            return;
        }
        if host.stopping.is_some() {
            self.error("A switch is in progress; hand off when it ends".into()).await;
            return;
        }
        let cur = host.cur();
        let (shared, session, events) = (self.shared().clone(), cur.session.clone(), self.events.clone());
        let from = cur.agent.clone();
        let task = tokio::spawn(async move {
            StepOut::Plain(crate::lifecycle::HandoffWriter::run(&shared, &session, note.as_deref(), &events).await)
        });
        host.handoff = Some(Handoff { to: from.clone(), from, n: 0, task, plain: true });
    }

    /// `Op::Interrupt` during a `/handoff`: no file stays behind. False when none runs.
    pub(crate) async fn stop_plain_handoff(&mut self, host: &mut Host) -> bool {
        if !host.handoff.as_ref().is_some_and(|h| h.plain) {
            return false;
        }
        if let Some(h) = host.handoff.take() {
            h.task.abort();
            let _ = h.task.await;
        }
        let text = crate::trouble::build("Handoff stopped", "nothing was written", "/handoff to try again");
        self.say(vec![text]).await;
        self.emit(Event::Activity { phase: crate::protocol::ActivityPhase::Idle, detail: None }).await;
        true
    }

    /// The end of a `/handoff`: its result, then `Idle`.
    pub(crate) async fn plain_done(&mut self, step: StepOut) {
        match step {
            StepOut::Plain(Ok(text)) => self.say(vec![text]).await,
            StepOut::Plain(Err(message)) => self.error(message).await,
            StepOut::Lost(reason) => self.error(crate::lifecycle::HandoffWriter::failed(&reason)).await,
            _ => {}
        }
        self.emit(Event::Activity { phase: crate::protocol::ActivityPhase::Idle, detail: None }).await;
    }

    pub(crate) async fn handoff_step(&mut self, host: &mut Host, step: StepOut) {
        let Some(h) = host.handoff.take() else { return };
        if h.plain {
            return self.plain_done(step).await;
        }
        match step {
            StepOut::Plain(_) => {}
            StepOut::Doc(Ok(path)) => self.begin_probe(host, h, path).await,
            StepOut::Doc(Err(reason)) | StepOut::Lost(reason) => self.handoff_failed(host, &h, reason).await,
            StepOut::Probe { state, result: Ok(line) } => self.promote(host, h, *state, line).await,
            StepOut::Probe { result: Err(reason), .. } => self.handoff_failed(host, &h, reason).await,
        }
    }

    /// Opens the new session from the document and verifies it in the background.
    async fn begin_probe(&mut self, host: &mut Host, h: Handoff, doc: PathBuf) {
        let shared = self.shared().clone();
        let Some(old) = host.find(&h.from) else { return };
        let (old_n, old_session, style) = (host.slots[old].n, host.slots[old].session.clone(), host.slots[old].style);
        let text = match std::fs::read_to_string(&doc) {
            Ok(text) => text,
            Err(e) => return self.handoff_failed(host, &h, format!("cannot read {}: {e}", doc.display())).await,
        };
        // A document an earlier try already extended is cut back to what the renderer wrote.
        let written = text.split_once("
## Since written
").map_or(text.as_str(), |(head, _)| head);
        let text = match crate::lifecycle::append_fresh(&shared, &old_session, written) {
            Ok(text) => text,
            Err(e) => return self.handoff_failed(host, &h, e.to_string()).await,
        };
        let library = match open_library(&shared) {
            Ok(library) => library,
            Err(reason) => return self.handoff_failed(host, &h, reason).await,
        };
        let begun = match crate::session::begin(&shared, &host.project, style, None, Some(&old_session)) {
            Ok(begun) => begun,
            Err(e) => return self.handoff_failed(host, &h, e.to_string()).await,
        };
        let session = begun.session.clone();
        let (id, path) = (session.0.clone(), doc.to_string_lossy().into_owned());
        let linked = shared.db.write(move |tx| {
            tx.execute("UPDATE sessions SET handoff_doc = ?1 WHERE id = ?2", (path, id))?;
            Ok(())
        });
        if let Err(e) = linked {
            self.drop_new_session(&session).await;
            return self.handoff_failed(host, &h, e.to_string()).await;
        }
        // The extended document is written only once the new session exists and is linked to it.
        if let Err(e) = std::fs::write(&doc, &text) {
            self.drop_new_session(&session).await;
            return self.handoff_failed(host, &h, format!("cannot update {}: {e}", doc.display())).await;
        }
        let started = shared
            .hooks
            .fire(&HookEvent::SessionStart {
                session: session.clone(),
                project: host.project.name.clone(),
                root: host.project.root.to_string_lossy().into_owned(),
                resumed: false,
            })
            .await;
        let state = SessionState {
            agent: begun.agent,
            style: begun.style.unwrap_or(style),
            session: session.clone(),
            turn: 1,
            library,
            project: host.project.clone(),
            start_context: started.context,
        };
        host.slots.push(Slot::new(h.n, session, style, OrchestratorState::Verifying, self.now()));
        self.emit_orchestrators(host).await;
        let io = self.make_io(1, &host.slots[host.slots.len() - 1].link());
        let seed = seed(h.n, old_n, &text);
        let task = tokio::spawn(async move {
            let mut state = state;
            let result = match state.agent.push_message(1, Message::user(seed)) {
                Ok(_) => verify::verify(&mut state.agent, &io).await,
                Err(e) => Err(e.to_string()),
            };
            StepOut::Probe { state: Box::new(state), result }
        });
        host.handoff = Some(Handoff { task, ..h });
    }

    /// The new orchestrator answered: the old one stops and the new one becomes current.
    async fn promote(&mut self, host: &mut Host, h: Handoff, state: SessionState, line: String) {
        let Some(new) = host.find(&h.to) else { return };
        host.slots[new].state = Some(state);
        self.emit(Event::Status {
            role: Role::Orchestrator,
            task: None,
            verb: "verified".into(),
            target: format!("{}: {line}", h.to.0),
            reason: None,
        })
        .await;
        let old = host.current;
        self.begin_stop(host, old, h.to);
    }

    /// Ends the new session (if any), removes its slot and puts the old orchestrator back to work.
    async fn handoff_failed(&mut self, host: &mut Host, h: &Handoff, reason: String) {
        if let Some(i) = host.find(&h.to) {
            let slot = host.slots.remove(i);
            self.drop_new_session(&slot.session).await;
        }
        if let Some(i) = host.find(&h.from) {
            host.slots[i].status = OrchestratorState::Working;
        }
        self.error(format!("handoff to {} failed: {reason}; {} continues", h.to.0, h.from.0)).await;
        self.emit_orchestrators(host).await;
    }

    async fn drop_new_session(&self, session: &SessionId) {
        let id = session.0.clone();
        self.shared().db.submit(move |tx| {
            tx.execute("UPDATE sessions SET title = 'handoff verification failed' WHERE id = ?1", (id,))?;
            Ok(())
        });
        self.end_session(session).await;
    }

    /// Starts stopping slot `from` in a task, so the op loop keeps running: the task cancels its
    /// turn (aborting it after ten seconds) and sweeps its own processes, subagents' stay.
    fn begin_stop(&self, host: &mut Host, from: usize, to: AgentId) {
        let slot = &mut host.slots[from];
        slot.cancel.send_replace(true);
        let (running, session) = (slot.running.take(), slot.session.0.clone());
        let task = tokio::spawn(async move {
            let mut state = None;
            if let Some(mut turn) = running {
                match tokio::time::timeout(STOP_WAIT, &mut turn).await {
                    Ok(Ok(st)) => state = Some(st),
                    Ok(Err(_)) => {}
                    Err(_) => turn.abort(),
                }
            }
            let _ = tokio::task::spawn_blocking(move || crate::exec::owners().sweep_session(&session)).await;
            state
        });
        host.stopping = Some(Stopping { from: slot.agent.clone(), to, task });
    }

    /// The stop task ended: the old slot is stopped, its queued prompt moves to `to`, which becomes current.
    pub(crate) async fn finish_stop(&mut self, host: &mut Host, state: Option<SessionState>) {
        let Some(stop) = host.stopping.take() else { return };
        let (Some(from), Some(to)) = (host.find(&stop.from), host.find(&stop.to)) else { return };
        let now = self.now();
        let old = &mut host.slots[from];
        if state.is_some() {
            old.state = state;
        }
        old.cancel.send_replace(false);
        old.status = OrchestratorState::Stopped;
        old.stopped_at = Some(now);
        let queued = old.queued.take();
        self.make_current(host, to).await;
        if let Some(prompt) = queued {
            host.slots[to].queued = Some(prompt);
            let notice = format!("prompt moved to {}", host.slots[to].agent.0);
            self.say(vec![notice]).await;
        }
    }

    /// Makes slot `to` the current one; the one left must already be stopped.
    async fn make_current(&mut self, host: &mut Host, to: usize) {
        let from = host.cur().agent.clone();
        host.cur().current.store(false, Ordering::SeqCst);
        let slot = &mut host.slots[to];
        slot.current.store(true, Ordering::SeqCst);
        slot.status = OrchestratorState::Working;
        slot.stopped_at = None;
        slot.expired_at = None;
        let target = slot.agent.clone();
        host.current = to;
        self.emit(Event::OrchestratorSwitched { from, to: target }).await;
        self.emit_orchestrators(host).await;
    }

    /// `/orchestrator n` and `Alt+n`. True when the switch began; it ends when the old slot has stopped.
    pub(crate) async fn switch_to(&mut self, host: &mut Host, agent: &AgentId) -> bool {
        let Some(to) = host.find(agent) else {
            self.error(format!("no orchestrator {}", agent.0)).await;
            return false;
        };
        if to == host.current {
            return false;
        }
        if host.stopping.is_some() {
            self.error("a switch is in progress; switch when it ends".into()).await;
            return false;
        }
        if host.handoff.is_some() {
            self.error("a handoff is in progress; switch when it ends".into()).await;
            return false;
        }
        match host.slots[to].status {
            OrchestratorState::Stopped => {}
            OrchestratorState::Expired => {
                let (now, (_, ttl)) = (self.now(), self.ttl());
                let at = host.slots[to].expired_at.unwrap_or(now);
                let ago = now.duration_since(at).unwrap_or(Duration::ZERO).as_secs() / 60;
                self.error(format!("{} expired {ago} min ago (orchestrators.ttl {ttl})", agent.0)).await;
                return false;
            }
            _ => {
                self.error(format!("{} is not ready to take over", agent.0)).await;
                return false;
            }
        }
        if host.slots[to].state.is_none() {
            match self.restore(host, to) {
                Ok(state) => host.slots[to].state = Some(state),
                Err(reason) => {
                    self.error(format!("cannot switch to {}: {reason}", agent.0)).await;
                    return false;
                }
            }
        }
        let from = host.current;
        self.begin_stop(host, from, agent.clone());
        true
    }

    /// Rebuilds a slot's state from the store, for a slot whose task had to be aborted.
    fn restore(&self, host: &Host, i: usize) -> Result<SessionState, String> {
        let shared = self.shared();
        let slot = &host.slots[i];
        let begun = crate::session::begin(shared, &host.project, slot.style, Some(slot.session.clone()), None)
            .map_err(|e| e.to_string())?;
        Ok(SessionState {
            agent: begun.agent,
            style: begun.style.unwrap_or(slot.style),
            session: slot.session.clone(),
            turn: begun.last_turn,
            library: open_library(shared)?,
            project: host.project.clone(),
            start_context: Vec::new(),
        })
    }

    /// `/orchestrator-kill n`: drops a stopped or expired slot and ends its session.
    pub(crate) async fn kill(&mut self, host: &mut Host, agent: &AgentId) {
        let Some(i) = host.find(agent) else {
            self.error(format!("no orchestrator {}", agent.0)).await;
            return;
        };
        if i == host.current {
            self.error(format!("{} is the current orchestrator: use /handoff-next or /quit", agent.0)).await;
            return;
        }
        if host.handoff.as_ref().is_some_and(|h| h.to == *agent || h.from == *agent) {
            self.error(format!("{} is part of the handoff in progress", agent.0)).await;
            return;
        }
        if host.stopping.as_ref().is_some_and(|s| s.to == *agent || s.from == *agent) {
            self.error(format!("{} is part of the switch in progress", agent.0)).await;
            return;
        }
        let slot = host.slots.remove(i);
        if i < host.current {
            host.current -= 1;
        }
        if slot.status != OrchestratorState::Expired {
            self.end_session(&slot.session).await;
        }
        self.emit_orchestrators(host).await;
    }

    /// The once-a-minute check: a stopped slot past `orchestrators.ttl` drops its state and ends its session.
    pub(crate) async fn expire(&mut self, host: &mut Host) {
        let (now, ttl) = (self.now(), self.ttl().0);
        let mut changed = false;
        let taking_over = host.stopping.as_ref().map(|s| s.to.clone());
        for slot in host.slots.iter_mut().filter(|s| Some(&s.agent) != taking_over.as_ref()) {
            let Some(due) = slot.stopped_at.map(|t| t + ttl).filter(|due| slot.status == OrchestratorState::Stopped && now >= *due)
            else {
                continue;
            };
            slot.status = OrchestratorState::Expired;
            slot.expired_at = Some(due);
            slot.state = None;
            self.end_session(&slot.session).await;
            changed = true;
        }
        if changed {
            self.emit_orchestrators(host).await;
        }
    }
}
