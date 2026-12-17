//! The session engine: `Op` dispatch, approvals, interrupt, pause and resume, and the
//! extension traits later deliverables plug into.

use std::any::{Any, TypeId};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use futures_util::future::BoxFuture;
use sha2::{Digest, Sha256};
use teff_provider::{Image, ImageType};
use teff_store::{Db, Library, ProjectRef, new_id, now_ms};
use tokio::sync::mpsc::{Receiver, Sender};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;

use crate::agent::{Agent, AgentSpec};
use crate::config::{self, Settings};
use crate::context::{Prefix, PrefixPart, SessionInfo, TurnPart};
use crate::facts::Facts;
use crate::hooks::{Hook, HookBus, HookDecision, HookEvent};
use crate::models::Models;
use crate::orchestrators::{Host, SlotIo, host};
use crate::permission::{AskWrites, Permissions};
use crate::protocol::{
    ActivityPhase, AgentId, ApprovalDecision, DecidedBy, Event, MenuAct, Op, OrchestratorState, OutputStyle, PermissionMode,
    RequestId, Role, SessionId, TurnId,
};
use crate::session::Approvals;
use crate::tool::{Action, AgentInfo, Tool, ToolCx, ToolProvider};

/// Everything that can end a turn or a session abnormally.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
    #[error(transparent)]
    Provider(#[from] teff_provider::ProviderError),
    #[error(transparent)]
    Config(#[from] config::ConfigError),
    #[error("cancelled")]
    Cancelled,
    #[error("the loop is capped at {0} model calls per run")]
    CapReached(u32),
    #[error("the front end closed the protocol channel")]
    Closed,
    /// A wiring mistake found at session open, such as two tools with one name.
    #[error("{0}")]
    Build(String),
    #[error("{0}")]
    Internal(String),
}

// ---------------------------------------------------------------------------------------
// Shared state

/// What every agent of a session shares.
pub struct Shared {
    pub models: Arc<dyn Models>,
    pub hooks: Arc<HookBus>,
    pub permissions: Arc<dyn Permissions>,
    pub write_checks: Vec<Arc<dyn WriteCheck>>,
    pub call_guards: Vec<Arc<dyn CallGuard>>,
    pub facts: Arc<Facts>,
    pub db: Arc<Db>,
    pub settings: Arc<Settings>,
    pub root: std::path::PathBuf,
    pub folder: std::path::PathBuf,
    pub tool_providers: Vec<Arc<dyn ToolProvider>>,
    pub prefix_parts: Vec<Arc<dyn PrefixPart>>,
    pub turn_parts: Vec<Arc<dyn TurnPart>>,
    /// `None` when the index could not be opened.
    pub index: Option<Arc<crate::index::CodeIndex>>,
    /// Live harness toggles, from `[harness]` at start.
    pub harness: crate::config::HarnessCell,
    /// The settings the models were last reloaded from (the start-up ones until a reload).
    loaded: Mutex<Arc<Settings>>,
    slots: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    mode: Mutex<PermissionMode>,
    /// Whether the front end shows text screens as menus (`Op::Screens`); off at start.
    screens: AtomicBool,
}

impl Shared {
    /// Whether a screen command prints as a menu.
    pub(crate) fn screens_on(&self) -> bool {
        self.screens.load(Ordering::SeqCst)
    }

    pub(crate) fn set_screens(&self, on: bool) {
        self.screens.store(on, Ordering::SeqCst);
    }

    pub fn mode(&self) -> PermissionMode {
        *self.mode.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Stores the settings of a reload and returns the ones they replace.
    pub(crate) fn swap_loaded(&self, settings: Arc<Settings>) -> Arc<Settings> {
        std::mem::replace(&mut *self.loaded.lock().unwrap_or_else(|p| p.into_inner()), settings)
    }

    pub(crate) fn store_mode(&self, mode: PermissionMode) {
        *self.mode.lock().unwrap_or_else(|p| p.into_inner()) = mode;
    }

    /// The builder's typed slots.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.slots.get(&TypeId::of::<T>())?.clone().downcast::<T>().ok()
    }

    /// The agent's tools from every provider, in provider order. The second value names the
    /// first duplicated tool name, if any (a build error at session open).
    pub fn tools_for(&self, info: &AgentInfo) -> (Vec<Arc<dyn Tool>>, Option<String>) {
        let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
        let mut duplicate = None;
        for provider in &self.tool_providers {
            for tool in provider.tools(info) {
                if tools.iter().any(|t| t.def().name == tool.def().name) {
                    duplicate.get_or_insert_with(|| tool.def().name.clone());
                } else {
                    tools.push(tool);
                }
            }
        }
        (tools, duplicate)
    }

    pub fn session_info(&self, session: &SessionId, role: Role, style: OutputStyle) -> SessionInfo {
        SessionInfo {
            session: session.clone(),
            role,
            root: self.root.clone(),
            settings: self.settings.clone(),
            style,
        }
    }

    /// The prefix for an agent with these tools.
    pub fn prefix_for(&self, s: &SessionInfo, tools: &[Arc<dyn Tool>]) -> Prefix {
        let mut s = s.clone();
        Arc::make_mut(&mut s.settings).config.harness = self.harness.get();
        Prefix::build(&self.prefix_parts, &s, tool_specs(tools))
    }
}

pub(crate) fn tool_specs(tools: &[Arc<dyn Tool>]) -> Vec<teff_provider::ToolSpec> {
    tools
        .iter()
        .map(|t| {
            let d = t.def();
            teff_provider::ToolSpec {
                name: d.name.clone(),
                description: d.description.clone(),
                schema: d.schema.clone(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Turn IO and approvals

#[derive(Default)]
pub(crate) struct ApprovalHub {
    pending: Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>,
}

impl ApprovalHub {
    fn register(&self) -> (RequestId, oneshot::Receiver<ApprovalDecision>) {
        let id = new_id();
        let (tx, rx) = oneshot::channel();
        self.lock().insert(id.clone(), tx);
        (RequestId(id), rx)
    }

    fn forget(&self, id: &RequestId) {
        self.lock().remove(&id.0);
    }

    /// False when no request has that id.
    fn resolve(&self, id: &RequestId, decision: ApprovalDecision) -> bool {
        match self.lock().remove(&id.0) {
            Some(tx) => {
                let _ = tx.send(decision);
                true
            }
            None => false,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<ApprovalDecision>>> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Completes when the flag turns true; never completes if the sender is gone.
pub(crate) async fn wait_cancel(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// What a running turn uses to talk to the front end.
pub struct TurnIo {
    events: Sender<Event>,
    cancel: watch::Receiver<bool>,
    approvals: Approvals,
    hub: Arc<ApprovalHub>,
    closed: Arc<AtomicBool>,
    turn: u32,
    hook_context: Mutex<Vec<String>>,
    images: Mutex<Vec<Image>>,
    /// The last `Event::Activity` sent, so the same phase and detail never go twice in a row.
    activity: Mutex<Option<(ActivityPhase, Option<String>)>>,
    /// Set on a subagent's IO: its events go out wrapped in `Event::Agent`.
    agent: Option<AgentId>,
    /// Set on an orchestrator slot's IO: while the flag is false the slot is not the current
    /// orchestrator and its events go out wrapped in `Event::Agent`.
    slot: Option<(AgentId, Arc<AtomicBool>)>,
    /// Set once an `Event::Error` has gone out on this IO.
    errored: AtomicBool,
}

/// Lifecycle events and lines spoken as the orchestrator are the manager's, never the agent's.
fn wraps(event: &Event) -> bool {
    !matches!(
        event,
        Event::SubagentQueued { .. }
            | Event::SubagentStarted { .. }
            | Event::SubagentStopped { .. }
            | Event::Status { role: Role::Orchestrator, .. }
    )
}

impl TurnIo {
    /// An IO with its own approval hub, for driving an [`Agent`] directly (tests, tools).
    pub fn detached(
        turn: u32,
        events: Sender<Event>,
        cancel: watch::Receiver<bool>,
        approvals: Approvals,
    ) -> Self {
        TurnIo {
            events,
            cancel,
            approvals,
            hub: Arc::new(ApprovalHub::default()),
            closed: Arc::new(AtomicBool::new(false)),
            turn,
            hook_context: Mutex::new(Vec::new()),
            images: Mutex::new(Vec::new()),
            activity: Mutex::new(None),
            agent: None,
            slot: None,
            errored: AtomicBool::new(false),
        }
    }

    /// The IO of a subagent: this one's events channel, approvals and closed flag, its own
    /// cancel, and every event it emits wrapped as `Event::Agent`.
    pub fn child(&self, agent: AgentId, cancel: watch::Receiver<bool>) -> TurnIo {
        TurnIo {
            events: self.events.clone(),
            cancel,
            approvals: self.approvals,
            hub: self.hub.clone(),
            closed: self.closed.clone(),
            turn: self.turn,
            hook_context: Mutex::new(Vec::new()),
            images: Mutex::new(Vec::new()),
            activity: Mutex::new(None),
            agent: Some(agent),
            slot: None,
            errored: AtomicBool::new(false),
        }
    }

    pub fn turn(&self) -> u32 {
        self.turn
    }

    /// A clone of the session events sender, for tasks that outlive a call.
    pub fn events_tx(&self) -> Sender<Event> {
        self.events.clone()
    }

    /// Images belong only to this turn; detached subagents start with none.
    pub fn take_images(&self) -> Vec<Image> {
        std::mem::take(&mut *self.images.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn approvals(&self) -> Approvals {
        self.approvals
    }

    /// False when the front end is gone; the turn then counts as cancelled. An
    /// `Event::Paused` (from the loop or a call guard) is followed by the `Paused` activity.
    pub async fn emit(&self, event: Event) -> bool {
        if matches!(event, Event::Error { .. }) {
            self.errored.store(true, Ordering::SeqCst);
        }
        let paused = matches!(event, Event::Paused { .. });
        let ok = self.send(event).await;
        if ok && paused {
            self.activity(ActivityPhase::Paused, None).await;
        }
        ok
    }

    async fn send(&self, event: Event) -> bool {
        let event = match event {
            // A pause ends at the time on the user's clock.
            Event::Paused { reason, until: Some(until) } => Event::Paused { reason, until: Some(crate::when::rfc3339_local(&until)) },
            other => other,
        };
        let event = match (&self.agent, &self.slot) {
            (Some(agent), _) if wraps(&event) => Event::Agent { agent: agent.clone(), event: Box::new(event) },
            (None, Some((agent, current))) if !current.load(Ordering::SeqCst) => {
                Event::Agent { agent: agent.clone(), event: Box::new(event) }
            }
            _ => event,
        };
        let ok = self.events.send(event).await.is_ok();
        if !ok {
            self.closed.store(true, Ordering::SeqCst);
        }
        ok
    }

    /// Sends `Event::Activity` when the phase or detail differs from the last one sent.
    pub async fn activity(&self, phase: ActivityPhase, detail: Option<String>) {
        {
            let mut last = self.activity.lock().unwrap_or_else(|p| p.into_inner());
            if last.as_ref().is_some_and(|(p, d)| *p == phase && *d == detail) {
                return;
            }
            *last = Some((phase, detail.clone()));
        }
        self.send(Event::Activity { phase, detail }).await;
    }

    pub fn cancel_rx(&self) -> watch::Receiver<bool> {
        self.cancel.clone()
    }

    /// Interrupted, or the front end is gone.
    pub fn cancelled(&self) -> bool {
        *self.cancel.borrow() || self.closed.load(Ordering::SeqCst)
    }

    /// Context that `UserPrompt` and `SessionStart` hooks added for this turn.
    pub fn hook_context(&self) -> Vec<String> {
        self.hook_context.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub(crate) fn set_hook_context(&self, ctx: Vec<String>) {
        *self.hook_context.lock().unwrap_or_else(|p| p.into_inner()) = ctx;
    }

    /// Asks the user and waits for `Op::Approval` with the request id, or for an interrupt
    /// (answered `Deny`). Headless sessions answer `Deny` without asking.
    pub async fn ask(&self, call: Option<crate::protocol::CallId>, action: String, reason: String) -> ApprovalDecision {
        if self.approvals == Approvals::DenyAll {
            return ApprovalDecision::Deny;
        }
        self.activity(ActivityPhase::Waiting, None).await;
        let (request, rx) = self.hub.register();
        let event = Event::ApprovalRequested {
            request: request.clone(),
            call,
            action,
            reason,
        };
        if !self.emit(event).await {
            self.hub.forget(&request);
            return ApprovalDecision::Deny;
        }
        let mut cancel = self.cancel.clone();
        tokio::select! {
            decision = rx => decision.unwrap_or(ApprovalDecision::Deny),
            () = wait_cancel(&mut cancel) => {
                self.hub.forget(&request);
                ApprovalDecision::Deny
            }
        }
    }

    /// Asks the user (gate and git asks). Same as [`Turn::approve`].
    pub fn approve(&self, action: String, reason: String) -> BoxFuture<'_, ApprovalDecision> {
        Box::pin(self.ask(None, action, reason))
    }
}

// ---------------------------------------------------------------------------------------
// Pipeline and turn

/// What a turn does with the prompt. `05-workflow` replaces the default.
pub trait Pipeline: Send + Sync {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>>;
}

/// The default: one agent, one run.
pub struct DirectPipeline;

impl Pipeline for DirectPipeline {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let (agent, io) = t.split();
            agent.run(prompt, io).await.map(|_| ())
        })
    }
}

/// Session state for one turn.
pub struct Turn<'s> {
    number: u32,
    agent: &'s mut Agent,
    io: &'s TurnIo,
    shared: &'s Arc<Shared>,
}

impl<'s> Turn<'s> {
    pub(crate) fn new(number: u32, agent: &'s mut Agent, io: &'s TurnIo, shared: &'s Arc<Shared>) -> Self {
        agent.context_mut().set_harness(shared.harness.clone());
        Turn {
            number,
            agent,
            io,
            shared,
        }
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn session(&self) -> &SessionId {
        self.agent.session()
    }

    /// The session's own agent.
    pub fn agent(&mut self) -> &mut Agent {
        self.agent
    }

    /// Events sender, approvals and the cancel flag.
    pub fn io(&self) -> &TurnIo {
        self.io
    }

    /// The agent and the IO together, for `agent.run(prompt, io)`.
    pub fn split(&mut self) -> (&mut Agent, &TurnIo) {
        (&mut *self.agent, self.io)
    }

    /// An agent with the same models, hooks, permissions and facts. Its tools come from the
    /// tool providers for `spec.info`; `prefix.tools` is replaced by them.
    pub fn spawn_agent(&self, spec: AgentSpec, prefix: Prefix) -> Agent {
        let (tools, _) = self.shared.tools_for(&spec.info);
        let mut agent = Agent::new(spec, prefix, tools, self.shared.clone());
        agent.context_mut().set_harness(self.shared.harness.clone());
        agent
    }

    /// Asks the user (gate and git asks).
    pub fn approve<'a>(&'a self, action: String, reason: String) -> BoxFuture<'a, ApprovalDecision> {
        self.io.approve(action, reason)
    }

    pub fn hooks(&self) -> &HookBus {
        &self.shared.hooks
    }

    pub fn facts(&self) -> &Facts {
        &self.shared.facts
    }

    pub fn settings(&self) -> &Arc<Settings> {
        &self.shared.settings
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.shared.db
    }

    pub fn mode(&self) -> PermissionMode {
        self.shared.mode()
    }

    pub fn cancelled(&self) -> bool {
        self.io.cancelled()
    }

    pub fn shared(&self) -> &Arc<Shared> {
        self.shared
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.shared.get()
    }
}

// ---------------------------------------------------------------------------------------
// Extension traits

pub trait Commands: Send + Sync {
    /// `/name args` as `route` returned it, called while no turn runs; never routed again.
    fn run<'a>(&'a self, name: &'a str, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()>;
    /// The command name `name` stands for (an alias or a unique prefix); `None` when it names none.
    fn canonical(&self, _name: &str) -> Option<String> {
        None
    }
    // [SOT:cmd:route] the name and arguments a typed command runs as; the identity unless a registry maps them.
    fn route(&self, name: &str, args: &str) -> (String, String) {
        (name.into(), args.into())
    }
    /// Called once after `SessionStarted` (the command list is sent from here).
    fn started<'a>(&'a self, _cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    /// `Op::MenuAction`, called while no turn runs: the command that opened the menu handles
    /// the key. The engine sends `MenuClosed` after an `esc`.
    fn menu<'a>(&'a self, _act: &'a MenuAct, _cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

pub trait Compactor: Send + Sync {
    /// Checked after each turn.
    fn due(&self, context_used: f32) -> bool;
    fn compact<'a>(&'a self, t: &'a mut Turn<'_>) -> BoxFuture<'a, Result<(), EngineError>>;
}

/// The action gate (`04b-gate/01`) installs one. Run on tools that write, after
/// `Permissions::check` and before any approval is asked.
pub trait WriteCheck: Send + Sync {
    fn check<'a>(
        &'a self,
        tool: &'a str,
        input: &'a serde_json::Value,
        actions: &'a [Action],
        cx: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// `09-context`'s budget ledger installs one. Run before each model request.
pub trait CallGuard: Send + Sync {
    fn before_model_call<'a>(
        &'a self,
        session: &'a SessionId,
        _model: &'a crate::models::Picked,
        _settings: &'a Settings,
        io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.before_call(session, io)
    }

    fn before_call<'a>(
        &'a self,
        session: &'a SessionId,
        io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>>;
}

#[derive(Default)]
pub(crate) struct CommandEffects {
    pub mode: Option<PermissionMode>,
    pub compact: bool,
    pub switch: Option<Option<SessionId>>,
    pub end: bool,
}

/// What a command can see and do. Effects that need the engine (mode confirmation, compaction,
/// switching sessions, ending) take place after the command returns.
pub struct CommandCx<'s> {
    events: &'s Sender<Event>,
    state: &'s mut SessionState,
    shared: &'s Arc<Shared>,
    pub(crate) effects: CommandEffects,
}

impl<'s> CommandCx<'s> {
    pub(crate) fn new(events: &'s Sender<Event>, state: &'s mut SessionState, shared: &'s Arc<Shared>) -> Self {
        CommandCx {
            events,
            state,
            shared,
            effects: CommandEffects::default(),
        }
    }

    pub fn events(&self) -> &Sender<Event> {
        self.events
    }

    pub fn shared(&self) -> &Arc<Shared> {
        self.shared
    }

    /// Whether the front end has asked for text screens (`Op::Screens { on: true }`).
    pub fn screens(&self) -> bool {
        self.shared.screens_on()
    }

    pub fn session(&self) -> &SessionId {
        &self.state.session
    }

    /// The last turn number started in this session.
    pub fn turn(&self) -> u32 {
        self.state.turn
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    pub fn folder(&self) -> &Path {
        &self.shared.folder
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.shared.db
    }

    pub fn facts(&self) -> &Facts {
        &self.shared.facts
    }

    pub fn settings(&self) -> &Arc<Settings> {
        &self.shared.settings
    }

    pub fn library(&self) -> &Library {
        &self.state.library
    }

    pub fn project(&self) -> &ProjectRef {
        &self.state.project
    }

    pub fn mode(&self) -> PermissionMode {
        self.shared.mode()
    }

    pub fn style(&self) -> OutputStyle {
        self.state.style
    }

    pub fn context_used(&self) -> f32 {
        self.state.agent.context_used()
    }

    /// As `Op::SetOutputStyle`.
    pub fn set_style(&mut self, s: OutputStyle) {
        self.state.set_style(self.shared, s);
    }

    /// As `Op::SetMode`, confirmation included.
    pub fn set_mode(&mut self, m: PermissionMode) {
        self.effects.mode = Some(m);
    }

    /// As `Op::Compact`, after the command returns.
    pub fn request_compact(&mut self) {
        self.effects.compact = true;
    }

    /// `None`: a fresh session (`/clear`); `Some`: resume that one.
    pub fn switch_session(&mut self, to: Option<SessionId>) {
        self.effects.switch = Some(to);
    }

    /// As `Op::Shutdown`.
    pub fn end(&mut self) {
        self.effects.end = true;
    }

    pub fn models(&self) -> &Arc<dyn Models> {
        &self.shared.models
    }

    /// Re-reads the settings files with the session's home, project and library and hands the
    /// result to [`Models::reload`], so role, effort and provider changes apply to the next
    /// request. Returns the load warnings; `Err` is the line to show (nothing changed).
    /// `settings()` keeps the start-up value for everything else.
    pub fn reload_settings(&mut self) -> Result<Vec<String>, String> {
        self.reload_changed().map(|(warnings, _)| warnings)
    }

    /// [`Self::reload_settings`] and the keys that differ from the previous reload (start-up before the first).
    pub fn reload_changed(&mut self) -> Result<(Vec<String>, Vec<String>), String> {
        // The project folder is `<home>/library/<name>-<id>/`.
        let home = self
            .shared
            .folder
            .parent()
            .and_then(Path::parent)
            .map(config::TeffHome::at)
            .ok_or_else(|| format!("no teff home above {}", self.shared.folder.display()))?;
        let project = &self.state.project;
        // Read before the load, so an edit made during it is still seen at the next turn boundary.
        let reload = self.shared.get::<crate::workflow::reload::ReloadState>().map(|state| {
            let seen = crate::workflow::reload::fingerprint(state.home.root(), &state.project.root);
            (state, seen)
        });
        let (settings, _) =
            config::load_with_sources(&home, project, &self.state.library, &project.root)
                .map_err(|e| e.to_string())?;
        crate::providers::registry(&settings.config, teff_provider::catalogue::embedded())
            .map_err(|e| e.to_string())?;
        let warnings = settings.warnings.clone();
        let settings = Arc::new(settings);
        let previous = self.shared.swap_loaded(settings.clone());
        let changed = changed_keys(&previous, &settings);
        self.shared.models.reload(settings);
        if let Some((state, seen)) = reload {
            *state.fingerprint.lock().unwrap_or_else(|p| p.into_inner()) = seen;
        }
        Ok((warnings, changed))
    }

    pub fn agent(&mut self) -> &mut Agent {
        &mut self.state.agent
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.shared.get()
    }
}

/// The harness controls that are off, as their `[harness]` key names.
pub fn harness_off(h: &config::Harness) -> Vec<&'static str> {
    let p = h.prompt;
    [
        ("rtk", h.rtk),
        ("cut", h.cut),
        ("read_trim", h.read_trim),
        ("search_shape", h.search_shape),
        ("stubs", h.stubs),
        ("compaction", h.compaction),
        ("memory_inject", h.memory_inject),
        ("prompt.output_rules", p.output_rules),
        ("prompt.instructions", p.instructions),
        ("prompt.sot", p.sot),
        ("prompt.skills_index", p.skills_index),
        ("prompt.memory", p.memory),
        ("prompt.turn_state", p.turn_state),
    ]
    .into_iter()
    .filter_map(|(name, on)| (!on).then_some(name))
    .collect()
}

/// The `harness` status note text: `harness: N off`, `None` when every control is on.
pub fn harness_note(h: &config::Harness) -> Option<String> {
    match harness_off(h).len() {
        0 => None,
        n => Some(format!("harness: {n} off")),
    }
}

/// The merged keys whose value differs between two loads.
pub(crate) fn changed_keys(before: &Settings, after: &Settings) -> Vec<String> {
    let none = config::Sources::default();
    let old: HashMap<String, serde_json::Value> =
        config::leaves(before, &none).into_iter().map(|l| (l.key, l.value)).collect();
    let mut changed: Vec<String> = config::leaves(after, &none)
        .into_iter()
        .filter(|l| old.get(&l.key) != Some(&l.value))
        .map(|l| l.key)
        .collect();
    changed.sort();
    changed
}

// ---------------------------------------------------------------------------------------
// Builder

#[derive(Default)]
pub struct EngineBuilder {
    tools: Vec<Arc<dyn ToolProvider>>,
    hooks: Vec<Arc<dyn Hook>>,
    permissions: Option<Arc<dyn Permissions>>,
    write_checks: Vec<Arc<dyn WriteCheck>>,
    call_guards: Vec<Arc<dyn CallGuard>>,
    prefix_parts: Vec<Arc<dyn PrefixPart>>,
    turn_parts: Vec<Arc<dyn TurnPart>>,
    commands: Option<Arc<dyn Commands>>,
    pipeline: Option<Arc<dyn Pipeline>>,
    compactor: Option<Arc<dyn Compactor>>,
    models: Option<Arc<dyn Models>>,
    slots: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    // Set by `session::open` before the wiring list runs.
    pub(crate) db: Option<Arc<Db>>,
    pub(crate) facts: Option<Arc<Facts>>,
    pub(crate) index: Option<Arc<crate::index::CodeIndex>>,
}

impl EngineBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tools(&mut self, p: Arc<dyn ToolProvider>) -> &mut Self {
        self.tools.push(p);
        self
    }

    pub fn hook(&mut self, h: Arc<dyn Hook>) -> &mut Self {
        self.hooks.push(h);
        self
    }

    /// Replaces `AskWrites`.
    pub fn permissions(&mut self, p: Arc<dyn Permissions>) -> &mut Self {
        self.permissions = Some(p);
        self
    }

    pub fn write_check(&mut self, c: Arc<dyn WriteCheck>) -> &mut Self {
        self.write_checks.push(c);
        self
    }

    pub fn call_guard(&mut self, g: Arc<dyn CallGuard>) -> &mut Self {
        self.call_guards.push(g);
        self
    }

    pub fn prefix_part(&mut self, p: Arc<dyn PrefixPart>) -> &mut Self {
        self.prefix_parts.push(p);
        self
    }

    pub fn turn_part(&mut self, p: Arc<dyn TurnPart>) -> &mut Self {
        self.turn_parts.push(p);
        self
    }

    pub fn commands(&mut self, c: Arc<dyn Commands>) -> &mut Self {
        self.commands = Some(c);
        self
    }

    pub fn pipeline(&mut self, p: Arc<dyn Pipeline>) -> &mut Self {
        self.pipeline = Some(p);
        self
    }

    pub fn compactor(&mut self, c: Arc<dyn Compactor>) -> &mut Self {
        self.compactor = Some(c);
        self
    }

    /// Tests; the default is `RoleModels`.
    pub fn models(&mut self, m: Arc<dyn Models>) -> &mut Self {
        self.models = Some(m);
        self
    }

    /// Typed slots for wiring: one value per type. A deliverable's `install` stores its shared
    /// object and a later one finds it.
    pub fn put<T: Send + Sync + 'static>(&mut self, v: Arc<T>) -> &mut Self {
        self.slots.insert(TypeId::of::<T>(), v);
        self
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.slots.get(&TypeId::of::<T>())?.clone().downcast::<T>().ok()
    }

    pub fn harness(&mut self, initial: crate::config::Harness) -> crate::config::HarnessCell {
        if let Some(cell) = self.get::<crate::config::HarnessCell>() {
            return (*cell).clone();
        }
        let cell = crate::config::HarnessCell::new(initial);
        self.put(Arc::new(cell.clone()));
        cell
    }

    /// The session's store, for hooks that write facts. Available while the wiring list runs.
    pub fn db(&self) -> Option<&Arc<Db>> {
        self.db.as_ref()
    }

    pub fn facts(&self) -> Option<&Arc<Facts>> {
        self.facts.as_ref()
    }

    /// The session's code index, when it could be opened.
    pub fn index(&self) -> Option<&Arc<crate::index::CodeIndex>> {
        self.index.as_ref()
    }

    pub(crate) fn finish(mut self, parts: BuildInputs) -> Result<Built, EngineError> {
        let harness = self.harness(parts.settings.config.harness);
        let permissions = self.permissions.unwrap_or_else(|| Arc::new(AskWrites));
        let hooks = Arc::new(HookBus::new(self.hooks, Some(parts.db.clone())));
        let shared = Arc::new(Shared {
            models: parts.models,
            hooks,
            permissions,
            write_checks: self.write_checks,
            call_guards: self.call_guards,
            facts: parts.facts,
            db: parts.db,
            harness,
            loaded: Mutex::new(parts.settings.clone()),
            settings: parts.settings,
            root: parts.root,
            folder: parts.folder,
            tool_providers: self.tools,
            prefix_parts: self.prefix_parts,
            turn_parts: self.turn_parts,
            index: self.index,
            slots: self.slots,
            mode: Mutex::new(PermissionMode::Manual),
            screens: AtomicBool::new(false),
        });
        shared.store_mode(shared.permissions.initial_mode());
        // The bus is held weakly: the store sits in the slots of the engine that owns the bus.
        if let Some(store) = shared.get::<crate::memory::MemoryStore>()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let bus = Arc::downgrade(&shared.hooks);
            store.set_notifier(Arc::new(move |w: crate::memory::MemoryWritten| {
                let Some(bus) = bus.upgrade() else { return };
                let event = HookEvent::MemoryWrite { session: SessionId(w.session.unwrap_or_default()), id: w.id, kind: w.kind };
                runtime.spawn(async move {
                    bus.fire(&event).await;
                });
            }));
        }
        Ok(Built {
            shared,
            pipeline: self.pipeline.unwrap_or_else(|| Arc::new(DirectPipeline)),
            commands: self.commands,
            compactor: self.compactor,
        })
    }

    pub(crate) fn take_models(&mut self) -> Option<Arc<dyn Models>> {
        self.models.take()
    }
}

pub(crate) struct BuildInputs {
    pub models: Arc<dyn Models>,
    pub facts: Arc<Facts>,
    pub db: Arc<Db>,
    pub settings: Arc<Settings>,
    pub root: std::path::PathBuf,
    pub folder: std::path::PathBuf,
}

/// The built engine: shared state plus the extension points.
pub(crate) struct Built {
    pub shared: Arc<Shared>,
    pub pipeline: Arc<dyn Pipeline>,
    pub commands: Option<Arc<dyn Commands>>,
    pub compactor: Option<Arc<dyn Compactor>>,
}

// ---------------------------------------------------------------------------------------
// Session state and the engine task

/// The session's mutable state; moves into the task that runs a turn and back out.
pub(crate) struct SessionState {
    pub agent: Agent,
    pub style: OutputStyle,
    pub session: SessionId,
    /// The last turn number started.
    pub turn: u32,
    pub library: Library,
    pub project: ProjectRef,
    /// Context from `SessionStart` hooks, added to every turn.
    pub start_context: Vec<String>,
}

impl SessionState {
    fn set_style(&mut self, shared: &Arc<Shared>, style: OutputStyle) {
        self.style = style;
        let info = shared.session_info(&self.session, self.agent.role(), style);
        self.agent.rebuild_prefix(&info);
        let (id, mode) = (self.session.0.clone(), enum_str(&style));
        shared.db.submit(move |tx| {
            tx.execute(
                "UPDATE sessions SET output_style = ?1, updated_at = ?2 WHERE id = ?3",
                (mode, now_ms(), id),
            )?;
            Ok(())
        });
    }
}

pub(crate) fn enum_str<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The orchestrator's model as `provider/model` and its effort, for `SessionStarted`; nothing
/// connects. The effort is shown only when the model is known to take one.
fn header_model(models: &dyn Models) -> (Option<String>, Option<String>) {
    let Some(key) = models.current(Role::Orchestrator) else {
        return (None, None);
    };
    let reasoning = models
        .choices()
        .iter()
        .any(|c| c.key == key && c.reasoning);
    let effort = models
        .effort(Role::Orchestrator)
        .filter(|_| reasoning)
        .map(|e| e.as_str().to_string());
    (Some(key.to_string()), effort)
}

/// How the engine task starts: what `session::open` hands over.
pub(crate) struct Launch {
    pub built: Built,
    pub state: SessionState,
    pub approvals: Approvals,
    pub resumed: bool,
    pub branch: Option<String>,
    /// `SessionOptions::mode`, applied through the `SetMode` path.
    pub requested_mode: Option<PermissionMode>,
}

pub(crate) struct Runtime {
    pub(crate) built: Built,
    approvals: Approvals,
    pub(crate) events: Sender<Event>,
    hub: Arc<ApprovalHub>,
    pub(crate) closed: Arc<AtomicBool>,
    pending_modes: HashMap<String, PermissionMode>,
    /// Sessions left by `/clear`, `/new` or `/resume`, ending in the background.
    ending: Vec<JoinHandle<()>>,
    /// Tasks started with a session that hold the database; cancelled, then joined, before the session reports it ended.
    background: Vec<(JoinHandle<()>, Option<Arc<AtomicBool>>)>,
    /// The current idle period: when it began, its turn and session, and whether it was compacted.
    pub(crate) idle: crate::kernel::idle::IdleState,
}

pub(crate) type TurnTask = JoinHandle<SessionState>;

const MAX_DEFERRED: usize = 8;

/// Places of the private channel a captured screen command prints to.
const CAPTURE_EVENTS: usize = 4096;

/// The id prefix of a menu built from a captured screen.
const SCREEN_MENU: &str = "screen-";

/// The engine task: reads `Op`s, runs turns as their own tasks, ends on `Shutdown`. The
/// orchestrator sessions of the run live in a [`Host`]; ops go to its current slot.
pub(crate) async fn run(launch: Launch, mut ops: Receiver<Op>, events: Sender<Event>) -> Result<(), EngineError> {
    let Launch {
        built,
        mut state,
        approvals,
        resumed,
        branch,
        requested_mode,
    } = launch;
    let mut rt = Runtime {
        built,
        approvals,
        events,
        hub: Arc::new(ApprovalHub::default()),
        closed: Arc::new(AtomicBool::new(false)),
        pending_modes: HashMap::new(),
        ending: Vec::new(),
        background: Vec::new(),
        idle: crate::kernel::idle::IdleState::default(),
    };

    if let Some(mailbox) = rt.shared().get::<crate::mailbox::Mailbox>() {
        mailbox.set_sink(Arc::new(crate::mailbox::EventSink::new(rt.events.clone())));
        mailbox.set_interactive(rt.approvals != Approvals::DenyAll);
    }
    rt.begin_session(&mut state, resumed, branch).await;
    if let Some(mode) = requested_mode {
        rt.request_mode(mode).await;
    }

    let mut host = Host::new(state);
    rt.emit_orchestrators(&host).await;
    let mut deferred: VecDeque<Op> = VecDeque::new();
    // Session id to the skill and the prompt a `/<skill> args` queued for its next turn.
    let mut skill_turns: HashMap<String, (String, String)> = HashMap::new();
    let mut shutdown = false;
    let mut ops_open = true;
    let mut failure: Option<EngineError> = None;
    let mut expiry = rt.expiry_interval();
    let idle_on = rt.shared().settings.workflow.kernel.enabled;
    let mut idle_tick = tokio::time::interval(std::time::Duration::from_secs(30));
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // What the idle arm received while it compacted; the op arm takes it before the channel.
    let mut early: Option<Option<Op>> = None;

    loop {
        let link = host.cur().link();
        if shutdown && host.stopping.is_some() {
            break;
        }
        if host.cur().running.is_none() && host.stopping.is_none() {
            let mut changed = false;
            let cur = host.cur_mut();
            if let Some(st) = cur.state.as_mut() {
                while let Some(op) = deferred.pop_front() {
                    if rt.idle_op(st, op, &link).await {
                        shutdown = true;
                    }
                }
                changed = cur.session != st.session;
            }
            if changed {
                host.sync_current();
                if host.slots.len() > 1 {
                    rt.emit_orchestrators(&host).await;
                }
            }
            if rt.closed.load(Ordering::SeqCst) {
                shutdown = true;
            }
            if shutdown {
                break;
            }
            let cur = host.cur_mut();
            if cur.queued.is_some() && cur.state.is_some() {
                let prompt = cur.queued.take().expect("checked");
                let st = cur.state.take().expect("checked");
                let skill_run = skill_turns.remove(&st.session.0).filter(|(_, text)| *text == prompt.0);
                if let Some((skill, _)) = &skill_run {
                    crate::skills::arm_for_turn(rt.shared(), &st.session, skill);
                }
                if let Some(gate) = rt.shared().get::<crate::overrides::OverrideGate>() {
                    let interactive = rt.approvals != Approvals::DenyAll;
                    gate.set_interactive(interactive);
                    if interactive && skill_run.is_none() {
                        gate.log().record_prompt(&st.session.0, &prompt.0);
                    }
                }
                cur.running = Some(rt.start_turn(st, prompt, &link));
            }
        }

        tokio::select! {
            (i, joined) = host::next_finished(&mut host.slots), if host.any_running() => {
                let slot = &mut host.slots[i];
                slot.running = None;
                match joined {
                    Ok(st) => slot.state = Some(st),
                    Err(e) => {
                        failure = Some(EngineError::Internal(format!("a turn task failed: {e}")));
                        break;
                    }
                }
                slot.cancel.send_replace(false);
            }
            step = host::next_step(&mut host.handoff), if host.handoff.is_some() => {
                rt.handoff_step(&mut host, step).await;
            }
            done = host::next_stop(&mut host.stopping), if host.stopping.is_some() => {
                rt.finish_stop(&mut host, done).await;
            }
            _ = expiry.tick() => rt.expire(&mut host).await,
            _ = idle_tick.tick(), if idle_on && early.is_none() && host.cur().running.is_none() => {
                early = crate::kernel::idle::on_tick(&mut rt, &mut host, &mut ops).await;
            }
            op = next_op(&mut early, &mut ops), if ops_open => match rt.route_op(op) {
                None => {
                    ops_open = false;
                    shutdown = true;
                    host.cancel_all();
                }
                Some(Op::UserPrompt { text, images }) => {
                    if host.cur().queued.is_some() {
                        rt.emit(Event::Error { message: "a prompt is already queued; wait for the turn to end".into() }).await;
                    } else {
                        match decode_images(images) {
                            Ok(images) => {
                                if !images.is_empty() {
                                    rt.emit(Event::Status {
                                        role: Role::Orchestrator,
                                        task: None,
                                        reason: None,
                                        verb: "attached".into(),
                                        target: format!("{} image(s)", images.len()),
                                    }).await;
                                }
                                host.cur_mut().queued = Some((text, images));
                            }
                            Err(message) => rt.emit(Event::Error { message }).await,
                        }
                    }
                }
                Some(Op::SlashCommand { name, args }) if crate::skills::runs_as_prompt(rt.shared(), &name, &args) => {
                    if host.cur().queued.is_some() {
                        rt.emit(Event::Error { message: "a prompt is already queued; wait for the turn to end".into() }).await;
                    } else {
                        let prompt = args.trim().to_string();
                        skill_turns.insert(host.cur().session.0.clone(), (name, prompt.clone()));
                        host.cur_mut().queued = Some((prompt, Vec::new()));
                    }
                }
                Some(Op::SlashCommand { name, args }) if rt.shared().get::<crate::commands::Registry>().is_some_and(|r| r.canonical(&name).as_deref() == Some("direct")) => {
                    if host.cur().queued.is_some() {
                        rt.emit(Event::Error { message: "a prompt is already queued; wait for the turn to end".into() }).await;
                    } else if args.trim().is_empty() {
                        rt.emit(Event::Error { message: "usage: /direct <prompt>".into() }).await;
                    } else {
                        if let Some(direct) = rt.shared().get::<crate::workflow::DirectTurns>() {
                            direct.mark(&host.cur().session);
                        }
                        host.cur_mut().queued = Some((args.trim().to_string(), Vec::new()));
                    }
                }
                Some(Op::Interrupt) => {
                    if host.cur().running.is_some() {
                        host.cur().cancel.send_replace(true);
                    } else {
                        rt.stop_plain_handoff(&mut host).await;
                    }
                }
                Some(Op::Compact) if host.cur().running.is_none() && host.cur().state.is_some() => {
                    rt.start_compaction(&mut host).await;
                }
                Some(Op::SlashCommand { name, args }) if args.trim().is_empty() && rt.is_compact(&name) && host.cur().running.is_none() && host.cur().state.is_some() => {
                    rt.start_compaction(&mut host).await;
                }
                Some(Op::Approval { request, decision }) => rt.approval(request, decision).await,
                Some(Op::AgentPrompt { agent, text }) => match rt.shared().get::<crate::subagents::Manager>() {
                    Some(manager) => {
                        if let Err(message) = manager.send(&agent, text) {
                            rt.emit(Event::Error { message }).await;
                        }
                    }
                    None => rt.emit(Event::Error { message: "subagents are not available".into() }).await,
                },
                Some(Op::AgentReply { id, decision, text }) => match rt.shared().get::<crate::mailbox::Mailbox>() {
                    Some(mailbox) => {
                        let answered = tokio::task::spawn_blocking(move || mailbox.answer(id, decision, &text, DecidedBy::User)).await;
                        match answered {
                            Ok(Ok(_)) => {}
                            Ok(Err(e)) => rt.emit(Event::Error { message: e.to_string() }).await,
                            Err(e) => rt.emit(Event::Error { message: format!("the reply failed: {e}") }).await,
                        }
                    }
                    None => rt.emit(Event::Error { message: "the agent mailbox is not available".into() }).await,
                },
                Some(Op::AgentInterrupt { agent }) => match rt.shared().get::<crate::subagents::Manager>() {
                    Some(manager) if manager.interrupt(&agent) => {}
                    _ => rt.emit(Event::Error { message: format!("no running agent {}", agent.0) }).await,
                },
                Some(Op::SetMode { mode }) => rt.request_mode(mode).await,
                Some(Op::Screens { on }) => rt.shared().set_screens(on),
                Some(Op::JobKill { job }) => {
                    if let Some(jobs) = rt.shared().get::<crate::jobs::Jobs>() {
                        jobs.kill(job);
                    }
                }
                Some(Op::JobOutput { job }) => {
                    let found = rt.shared().get::<crate::jobs::Jobs>().and_then(|jobs| jobs.output(job));
                    let (text, end) = found.unwrap_or_else(|| (String::new(), true));
                    rt.emit(Event::JobOutput { job, text, end }).await;
                }
                Some(Op::HandoffNext { note }) => rt.start_handoff(&mut host, note).await,
                Some(Op::SwitchOrchestrator { agent }) => {
                    if rt.switch_to(&mut host, &agent).await {
                        deferred.clear();
                    }
                }
                Some(Op::KillOrchestrator { agent }) => rt.kill(&mut host, &agent).await,
                Some(Op::SlashCommand { name, args }) if rt.host_name(&name).is_some_and(|n| n != "handoff" || (host.cur().running.is_none() && host.cur().state.is_some())) => {
                    let name = rt.host_name(&name).unwrap_or(name);
                    if rt.host_command(&mut host, &name, &args).await {
                        deferred.clear();
                    }
                }
                Some(Op::Shutdown) => {
                    shutdown = true;
                    host.cancel_all();
                }
                Some(op) => {
                    if deferred.len() >= MAX_DEFERRED {
                        rt.emit(Event::Error { message: "too many pending commands".into() }).await;
                    } else {
                        deferred.push_back(op);
                    }
                }
            },
        }
    }

    // Turns still running (shutdown, or a failure): let them finish their cancelled selves.
    host.cancel_all();
    match host.handoff.take() {
        // A headless run has no one to ask again: it waits for the handoff and prints its result.
        Some(handoff) if handoff.plain && rt.approvals == Approvals::DenyAll => {
            if let Ok(step) = handoff.task.await {
                rt.plain_done(step).await;
            }
        }
        Some(handoff) => handoff.task.abort(),
        None => {}
    }
    if let Some(stopping) = host.stopping.take() {
        let _ = stopping.task.await;
    }
    for slot in &mut host.slots {
        if let Some(task) = slot.running.take() {
            let _ = task.await;
        }
    }
    if let Some(manager) = rt.shared().get::<crate::subagents::Manager>() {
        manager.stop_all().await;
    }
    if let Some(jobs) = rt.shared().get::<crate::jobs::Jobs>() {
        jobs.end_all().await;
    }
    let live: Vec<SessionId> = host
        .slots
        .iter()
        .filter(|s| s.status != OrchestratorState::Expired)
        .map(|s| s.session.clone())
        .collect();
    for session in live {
        rt.end_session(&session).await;
    }
    // Sessions switched away from finish ending before this one reports it ended.
    for task in std::mem::take(&mut rt.ending) {
        let _ = task.await;
    }
    // Index and archive passes stop at their next safe point; every task then ends with the database released.
    let background = std::mem::take(&mut rt.background);
    for cancel in background.iter().filter_map(|(_, cancel)| cancel.as_ref()) {
        cancel.store(true, Ordering::Release);
    }
    for (task, _) in background {
        let _ = task.await;
    }
    rt.emit(Event::SessionEnded).await;
    match failure {
        Some(e) => {
            rt.emit(Event::Error { message: e.to_string() }).await;
            Err(e)
        }
        None => Ok(()),
    }
}

/// The op the idle arm handed back, else the next one from the channel.
async fn next_op(early: &mut Option<Option<Op>>, ops: &mut Receiver<Op>) -> Option<Op> {
    match early.take() {
        Some(op) => op,
        None => ops.recv().await,
    }
}

// [SOT:hooks:memory-write] One `MemoryWrite` per entry written since the last drain; none without a memory store.
pub(crate) async fn fire_memory_writes(shared: &Shared, session: &SessionId) {
    let Some(store) = shared.get::<crate::memory::MemoryStore>() else { return };
    for (id, kind) in store.take_written() {
        shared.hooks.fire(&HookEvent::MemoryWrite { session: session.clone(), id, kind }).await;
    }
}

/// `SessionEnd` hooks, `sessions.ended_at`, then a store flush.
async fn end_session(shared: &Arc<Shared>, session: &SessionId) {
    shared
        .hooks
        .fire(&HookEvent::SessionEnd {
            session: session.clone(),
        })
        .await;
    fire_memory_writes(shared, session).await;
    let id = session.0.clone();
    shared.db.submit(move |tx| {
        let now = now_ms();
        tx.execute(
            "UPDATE sessions SET ended_at = ?1, updated_at = ?1 WHERE id = ?2",
            (now, id),
        )?;
        Ok(())
    });
    let db = shared.db.clone();
    let _ = tokio::task::spawn_blocking(move || db.flush()).await;
}

impl Runtime {
    pub(crate) async fn emit(&self, event: Event) {
        if self.events.send(event).await.is_err() {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.built.shared
    }

    async fn begin_session(&mut self, st: &mut SessionState, resumed: bool, branch: Option<String>) {
        let shared = self.shared();
        // Writes made before the session started are not this session's `memory_write` events.
        if let Some(store) = shared.get::<crate::memory::MemoryStore>() {
            store.take_written();
        }
        let outcome = shared
            .hooks
            .fire(&HookEvent::SessionStart {
                session: st.session.clone(),
                project: st.project.name.clone(),
                root: st.project.root.to_string_lossy().into_owned(),
                resumed,
            })
            .await;
        st.start_context = outcome.context;
        let (model, effort) = header_model(shared.models.as_ref());
        self.emit(Event::SessionStarted {
            session: st.session.clone(),
            project: st.project.name.clone(),
            branch,
            mode: shared.mode(),
            output_style: st.style,
            model,
            effort,
        })
        .await;
        if let Some(text) = harness_note(&shared.harness.get()) {
            self.emit(Event::StatusNote { key: "harness".into(), text }).await;
        }
        // The name of a session goes out with its start.
        if resumed {
            let id = st.session.0.clone();
            let found = shared.db.flush().and_then(|()| shared.db.read(|c| teff_store::rows::session(c, &id)));
            if let Some(name) = found.ok().flatten().and_then(|row| row.title).filter(|name| !name.trim().is_empty()) {
                self.emit(Event::StatusNote { key: "session.name".into(), text: name }).await;
            }
        }
        let note = crate::memory::check::start_note(shared.db.clone(), st.project.root.clone(), self.events.clone());
        self.background.retain(|(t, _)| !t.is_finished());
        self.background.push((note, None));
        let shared = self.shared().clone();
        let index = crate::memory::recall::sources::start_index(shared.db.clone(), st.project.root.clone(), shared.settings.clone());
        let archive = crate::memory::archive::start_due(
            shared.db.clone(),
            st.project.root.clone(),
            shared.folder.clone(),
            shared.settings.clone(),
            self.events.clone(),
        );
        for (task, cancel) in index.into_iter().chain(archive) {
            self.background.push((task, Some(cancel)));
        }
        if let Some(gate) = shared.get::<crate::gate::GateBridge>() {
            gate.show_warnings(self.events.clone()).await;
        }
        if let Some(commands) = self.built.commands.clone() {
            let shared = self.built.shared.clone();
            let mut cx = CommandCx::new(&self.events, st, &shared);
            commands.started(&mut cx).await;
            let mode = cx.effects.mode;
            if let Some(mode) = mode {
                self.request_mode(mode).await;
            }
        }
    }

    pub(crate) async fn end_session(&self, session: &SessionId) {
        end_session(self.shared(), session).await;
    }

    async fn approval(&mut self, request: RequestId, decision: ApprovalDecision) {
        if let Some(mode) = self.pending_modes.remove(&request.0) {
            if decision != ApprovalDecision::Deny {
                self.built.shared.permissions.confirm_mode(mode);
                self.apply_mode(mode).await;
            }
            return;
        }
        self.hub.resolve(&request, decision);
    }

    /// `Op::SetMode`: confirm first when the policy asks to.
    async fn request_mode(&mut self, mode: PermissionMode) {
        match self.built.shared.permissions.needs_confirm(mode) {
            Some(prompt) => {
                if self.approvals == Approvals::DenyAll {
                    self.emit(Event::Error {
                        message: format!("cannot switch to {mode} mode: no one to approve (headless); confirm it once in a session with /mode {mode}", mode = mode.as_str()),
                    })
                    .await;
                    return;
                }
                let request = RequestId(new_id());
                self.pending_modes.insert(request.0.clone(), mode);
                self.emit(Event::ApprovalRequested {
                    request,
                    call: None,
                    action: format!("switch to {} mode", mode.as_str()),
                    reason: prompt,
                })
                .await;
            }
            None => self.apply_mode(mode).await,
        }
    }

    async fn apply_mode(&self, mode: PermissionMode) {
        let shared = self.shared();
        match shared.permissions.set_mode(mode) {
            Ok(()) => {
                let changed = shared.mode() != mode;
                shared.store_mode(mode);
                if changed {
                    self.emit(Event::ModeChanged { mode }).await;
                }
            }
            Err(line) => self.emit(Event::Error { message: line }).await,
        }
    }

    /// A received slash command mapped through `Commands::route`; every other op unchanged.
    fn route_op(&self, op: Option<Op>) -> Option<Op> {
        match (op, self.built.commands.as_ref()) {
            (Some(Op::SlashCommand { name, args }), Some(commands)) => {
                let (name, args) = commands.route(&name, &args);
                Some(Op::SlashCommand { name, args })
            }
            (op, _) => op,
        }
    }

    /// Handles an op that needs the session state. True: shut down.
    async fn idle_op(&mut self, st: &mut SessionState, op: Op, link: &SlotIo) -> bool {
        match op {
            Op::SetOutputStyle { style } => st.set_style(&self.built.shared, style),
            Op::Compact => self.compact(st, link).await,
            Op::SlashCommand { name, args } => {
                let Some(commands) = self.built.commands.clone() else {
                    self.emit(Event::Error { message: format!("unknown command /{name}") }).await;
                    return false;
                };
                let shared = self.built.shared.clone();
                if shared.screens_on() && crate::commands::screens::wants(&name, &args) {
                    let args = if name == "help" && args.trim().is_empty() { "keys".to_owned() } else { args };
                    return self.capture(&commands, st, &name, &args, None, link).await;
                }
                let mut cx = CommandCx::new(&self.events, st, &shared);
                commands.run(&name, &args, &mut cx).await;
                let effects = cx.effects;
                return self.apply_effects(st, effects, link).await;
            }
            Op::MenuAction { menu, row, key, input } => {
                let Some(commands) = self.built.commands.clone() else {
                    return false;
                };
                let esc = key == "esc";
                let act = MenuAct { menu: menu.clone(), row, key, input };
                if menu.starts_with(SCREEN_MENU) && !esc {
                    return self.screen_action(&commands, st, act, link).await;
                }
                let shared = self.built.shared.clone();
                let mut cx = CommandCx::new(&self.events, st, &shared);
                commands.menu(&act, &mut cx).await;
                let effects = cx.effects;
                if esc {
                    self.emit(Event::MenuClosed { menu }).await;
                }
                return self.apply_effects(st, effects, link).await;
            }
            _ => {}
        }
        false
    }

    /// A key on a captured screen: the command line `screens::act` gives runs as a typed command,
    /// then the screen's own command is captured again with the same row selected. True: shut down.
    async fn screen_action(&mut self, commands: &Arc<dyn Commands>, st: &mut SessionState, act: MenuAct, link: &SlotIo) -> bool {
        let Some(line) = crate::commands::screens::act(&act) else {
            return false;
        };
        let line = line.trim().trim_start_matches('/');
        let (word, rest) = line.split_once(char::is_whitespace).map_or((line, ""), |(w, r)| (w, r.trim_start()));
        let (name, args) = commands.route(word, rest);
        let shared = self.built.shared.clone();
        let mut cx = CommandCx::new(&self.events, st, &shared);
        commands.run(&name, &args, &mut cx).await;
        let effects = cx.effects;
        if self.apply_effects(st, effects, link).await {
            return true;
        }
        let screen = act.menu.strip_prefix(SCREEN_MENU).unwrap_or_default();
        let (name, args) = commands.route(screen, "");
        self.capture(commands, st, &name, &args, act.row, link).await
    }

    /// Runs a screen command on a private channel: its `Text` events are kept, every other event goes
    /// out at once. When it has ended and its effects are applied, `screens::menu` turns the kept text
    /// into one menu (with the tabs of `primaries::tabs`); without one, or after an error, the kept events
    /// go out unchanged. True: shut down.
    async fn capture(
        &mut self,
        commands: &Arc<dyn Commands>,
        st: &mut SessionState,
        name: &str,
        args: &str,
        selected: Option<String>,
        link: &SlotIo,
    ) -> bool {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Event>(CAPTURE_EVENTS);
        let shared = self.built.shared.clone();
        let mut kept: Vec<Event> = Vec::new();
        let mut failed = false;
        let mut cx = CommandCx::new(&tx, st, &shared);
        {
            let run = commands.run(name, args, &mut cx);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    () = &mut run => break,
                    Some(event) = rx.recv() => self.keep_or_send(event, &mut kept, &mut failed).await,
                }
            }
        }
        let effects = cx.effects;
        while let Ok(event) = rx.try_recv() {
            self.keep_or_send(event, &mut kept, &mut failed).await;
        }
        let quit = self.apply_effects(st, effects, link).await;
        let menu = if failed { None } else { crate::commands::screens::menu(name, &kept) };
        match menu {
            Some(mut menu) => {
                if menu.tabs.is_empty() {
                    menu.tabs = crate::commands::primaries::tabs(&menu.menu);
                }
                if let Some(row) = selected
                    && menu.rows.iter().any(|r| r.key == row)
                {
                    menu.selected = Some(row);
                }
                self.emit(menu.into()).await;
            }
            None => {
                for event in kept {
                    self.emit(event).await;
                }
            }
        }
        quit
    }

    /// Keeps a `Text` event of a captured command; sends any other at once.
    async fn keep_or_send(&self, event: Event, kept: &mut Vec<Event>, failed: &mut bool) {
        if matches!(event, Event::Text { .. }) {
            kept.push(event);
            return;
        }
        if matches!(event, Event::Error { .. }) {
            *failed = true;
        }
        self.emit(event).await;
    }

    async fn apply_effects(&mut self, st: &mut SessionState, fx: CommandEffects, link: &SlotIo) -> bool {
        if let Some(mode) = fx.mode {
            self.request_mode(mode).await;
        }
        if fx.compact {
            self.compact(st, link).await;
        }
        if let Some(to) = fx.switch {
            self.switch_session(st, to).await;
        }
        fx.end
    }

    /// Begins the new session first (its `SessionStarted` goes out at once), then ends the old
    /// one in a spawned task, so its `SessionEnd` hooks and store write never delay the new
    /// one. A failed begin keeps the old session running and current.
    async fn switch_session(&mut self, st: &mut SessionState, to: Option<SessionId>) {
        let shared = self.built.shared.clone();
        let project = st.project.clone();
        let begun = match crate::session::begin(&shared, &project, st.style, to, None) {
            Ok(b) => b,
            Err(e) => {
                self.emit(Event::Error { message: e.to_string() }).await;
                return;
            }
        };
        let old = std::mem::replace(&mut st.session, begun.session);
        st.agent = begun.agent;
        st.style = begun.style.unwrap_or(st.style);
        st.turn = begun.last_turn;
        let branch = crate::session::read_branch(&project.root);
        self.begin_session(st, begun.resumed, branch).await;
        if old == st.session {
            return; // resumed the session that was already current
        }
        self.ending.retain(|t| !t.is_finished());
        self.ending.push(tokio::spawn(async move { end_session(&shared, &old).await }));
    }

    /// Whether `name` is `/compact`.
    fn is_compact(&self, name: &str) -> bool {
        self.shared().get::<crate::commands::Registry>().is_some_and(|r| r.canonical(name).as_deref() == Some("compact"))
    }

    // A manual compaction runs as a task of the slot, so `Op::Interrupt` can stop it.
    async fn start_compaction(&self, host: &mut Host) {
        let Some(compactor) = self.built.compactor.clone() else {
            self.emit(Event::Error { message: "no compactor installed".into() }).await;
            return;
        };
        let link = host.cur().link();
        let Some(mut st) = host.cur_mut().state.take() else { return };
        link.cancel.send_replace(false);
        let io = self.make_io(st.turn, &link);
        let shared = self.built.shared.clone();
        host.cur_mut().running = Some(tokio::spawn(async move {
            {
                let mut turn = Turn::new(st.turn, &mut st.agent, &io, &shared);
                if let Err(e) = compactor.compact(&mut turn).await {
                    io.emit(Event::Error { message: e.to_string() }).await;
                }
            }
            st
        }));
    }

    pub(crate) async fn compact(&mut self, st: &mut SessionState, link: &SlotIo) {
        let Some(compactor) = self.built.compactor.clone() else {
            self.emit(Event::Error { message: "no compactor installed".into() }).await;
            return;
        };
        let io = self.make_io(st.turn, link);
        let shared = self.built.shared.clone();
        let mut turn = Turn::new(st.turn, &mut st.agent, &io, &shared);
        if let Err(e) = compactor.compact(&mut turn).await {
            self.emit(Event::Error { message: e.to_string() }).await;
        }
    }

    /// The IO of a turn of the slot `link` belongs to.
    pub(crate) fn make_io(&self, turn: u32, link: &SlotIo) -> TurnIo {
        TurnIo {
            events: self.events.clone(),
            cancel: link.cancel.subscribe(),
            approvals: self.approvals,
            hub: self.hub.clone(),
            closed: self.closed.clone(),
            turn,
            hook_context: Mutex::new(Vec::new()),
            images: Mutex::new(Vec::new()),
            activity: Mutex::new(None),
            agent: None,
            slot: Some((link.agent.clone(), link.current.clone())),
            errored: AtomicBool::new(false),
        }
    }

    fn start_turn(&self, mut st: SessionState, (prompt, images): (String, Vec<Image>), link: &SlotIo) -> TurnTask {
        st.turn += 1;
        link.cancel.send_replace(false);
        let io = self.make_io(st.turn, link);
        *io.images.lock().unwrap_or_else(|p| p.into_inner()) = images;
        let shared = self.built.shared.clone();
        let pipeline = self.built.pipeline.clone();
        let compactor = self.built.compactor.clone();
        tokio::spawn(run_turn(st, shared, pipeline, compactor, io, prompt))
    }
}

fn decode_images(inputs: Vec<crate::protocol::ImageInput>) -> Result<Vec<Image>, String> {
    const MAX_BYTES: usize = 5 * 1024 * 1024;
    inputs.into_iter().enumerate()
        .map(|(i, input)| {
            let name = input.name.unwrap_or_else(|| format!("image {}", i + 1));
            let kind = ImageType::from_mime(&input.mime)
                .ok_or_else(|| format!("{name}: unknown image mime {}", input.mime))?;
            if input.data.len() > MAX_BYTES.div_ceil(3) * 4 {
                return Err(format!("{name}: image exceeds 5 MB"));
            }
            let data = base64::engine::general_purpose::STANDARD.decode(&input.data)
                .map_err(|_| format!("{name}: invalid image base64"))?;
            if data.len() > MAX_BYTES {
                return Err(format!("{name}: image exceeds 5 MB"));
            }
            if data.is_empty() {
                return Err(format!("{name}: image data is empty"));
            }
            let matches_type = match kind {
                ImageType::Png => data.starts_with(b"\x89PNG\r\n\x1a\n"),
                ImageType::Jpeg => data.starts_with(&[0xff, 0xd8, 0xff]),
                ImageType::Gif => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
                ImageType::Webp => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
            };
            if !matches_type {
                return Err(format!("{name}: image magic bytes do not match {}", kind.mime()));
            }
            Ok(Image {
                kind,
                sha256: Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect(),
                data: data.into(),
                width: input.width,
                height: input.height,
            })
        })
        .collect()
}

/// Marks the session's code index busy while a turn runs, on every way out of it.
struct TurnBusy(Option<Arc<crate::index::CodeIndex>>);

impl TurnBusy {
    fn begin(shared: &Shared) -> Self {
        if let Some(index) = &shared.index {
            index.gate().set_busy(true);
        }
        TurnBusy(shared.index.clone())
    }
}

impl Drop for TurnBusy {
    fn drop(&mut self) {
        if let Some(index) = &self.0 {
            index.gate().set_busy(false);
        }
    }
}

/// One turn: `TurnStarted`, `UserPrompt` hooks, the pipeline, `TurnEnd` hooks, the `turn`
/// fact, `TurnEnded`, then the compactor check.
async fn run_turn(
    mut st: SessionState,
    shared: Arc<Shared>,
    pipeline: Arc<dyn Pipeline>,
    compactor: Option<Arc<dyn Compactor>>,
    io: TurnIo,
    prompt: String,
) -> SessionState {
    let _busy = TurnBusy::begin(&shared);
    st.agent.context_mut().set_harness(shared.harness.clone());
    if let Some(state) = shared.get::<crate::workflow::reload::ReloadState>()
        && let Some(done) = crate::workflow::reload::at_boundary(&shared, &state)
    {
        io.emit(done.event()).await;
        for message in done.warnings {
            io.emit(Event::Error { message }).await;
        }
    }
    if let Some(s) = shared.get::<crate::subagents::slash::Skipped>() {
        let lines = std::mem::take(&mut *s.0.lock().unwrap_or_else(|p| p.into_inner()));
        for message in lines {
            io.emit(Event::Error { message }).await;
        }
    }
    let number = io.turn();
    io.emit(Event::TurnStarted {
        turn: TurnId(number.to_string()),
    })
    .await;
    crate::trace::state::record_turn_state(&shared, &st, number);

    let gate = shared
        .hooks
        .fire(&HookEvent::UserPrompt {
            session: st.session.clone(),
            turn: number,
            prompt: prompt.clone(),
        })
        .await;
    if gate.decision == Some(HookDecision::Deny) {
        let named = gate.reason.unwrap_or_else(|| "blocked by a hook".into());
        let reason = if named.contains("next:") { named } else { format!("{named}; next: change the prompt the hook named, or ask the user") };
        io.emit(Event::Denied {
            action: "prompt".into(),
            reason,
        })
        .await;
        io.activity(ActivityPhase::Idle, None).await;
        io.emit(Event::TurnEnded {
            turn: TurnId(number.to_string()),
        })
        .await;
        return st;
    }
    let mut ctx = st.start_context.clone();
    ctx.extend(gate.context);
    io.set_hook_context(ctx);

    let (mut failed, mut errored) = (false, false);
    {
        let mut turn = Turn::new(number, &mut st.agent, &io, &shared);
        if let Err(e) = pipeline.turn(&mut turn, prompt).await {
            failed = true;
            if !matches!(e, EngineError::Cancelled) {
                errored = true;
                io.emit(Event::Error { message: e.to_string() }).await;
            }
        }
    }

    if (errored || io.errored.load(Ordering::SeqCst)) && let Some(log) = shared.get::<crate::skills::InvocationLog>() {
        log.fail(&st.session, number);
    }
    shared
        .hooks
        .fire(&HookEvent::TurnEnd {
            session: st.session.clone(),
            turn: number,
        })
        .await;
    fire_memory_writes(&shared, &st.session).await;
    st.agent.finish_turn(number, failed || io.cancelled());
    io.activity(ActivityPhase::Idle, None).await;
    io.emit(Event::TurnEnded {
        turn: TurnId(number.to_string()),
    })
    .await;

    if let Some(compactor) = compactor
        && !io.cancelled()
        && compactor.due(st.agent.context_used())
    {
        let mut turn = Turn::new(number, &mut st.agent, &io, &shared);
        if let Err(e) = compactor.compact(&mut turn).await {
            io.emit(Event::Error { message: e.to_string() }).await;
        }
    }
    st
}
