//! Subagents: a semaphore cap with a queue, depth 1, single-writer file leases, briefs, typed
//! returns, an independent reviewer, the `spawn` tool, the task runner and `/agents`.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::commands::Registry;
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::engine::{CallGuard, CommandCx, Commands, EngineBuilder, TurnIo};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::{AgentId, MenuAct, Role, SessionId, TaskId};
use crate::session::Prepared;

mod agents_cmd;
pub mod brief;
pub mod display;
pub mod hook_agent;
pub mod leases;
mod manager;
pub mod returns;
mod runner;
pub mod slash;
mod spawn_tool;

pub use agents_cmd::AgentsCommand;
pub use leases::Leases;
pub(crate) use manager::inbox_text;
pub use manager::{Manager, Pending, SpawnCx, WaitGuard};
pub(crate) use runner::{Ledger, run_declared, run_declared_at, run_declared_with_timeout};
pub use runner::SubagentRunner;
pub use spawn_tool::SpawnTools;

/// What a spawned agent is. `Explore` answers from the worker model and cannot write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubRole {
    Explore,
    Worker,
    Implementor,
    Reviewer,
    /// A one-shot text agent started by the harness or the user; never spawned by the lead.
    Utility,
}

impl SubRole {
    pub fn label(self) -> &'static str {
        match self {
            SubRole::Explore => "explore",
            SubRole::Worker => "worker",
            SubRole::Implementor => "implementor",
            SubRole::Reviewer => "reviewer",
            SubRole::Utility => "utility",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [SubRole::Explore, SubRole::Worker, SubRole::Implementor, SubRole::Reviewer]
            .into_iter()
            .find(|r| r.label() == text)
    }

    /// The role that picks the model.
    pub fn role(self) -> Role {
        match self {
            SubRole::Explore | SubRole::Worker => Role::Worker,
            SubRole::Implementor => Role::Implementor,
            SubRole::Reviewer => Role::Reviewer,
            SubRole::Utility => Role::Utility,
        }
    }

    pub fn writes(self) -> bool {
        matches!(self, SubRole::Worker | SubRole::Implementor)
    }
}

/// The role an agent id was made for (`worker-2` is `worker`).
pub fn label_of(agent: &AgentId) -> &str {
    agent.0.rsplit_once('-').map_or(agent.0.as_str(), |(label, _)| label)
}

#[derive(Clone, Debug)]
pub struct SpawnRequest {
    pub role: SubRole,
    pub task: Option<TaskId>,
    pub goal: String,
    pub context: Vec<PathBuf>,
    pub write_set: Vec<String>,
    pub checks: Vec<String>,
    /// Exact shell commands a plan task declared; the harness runs them after the agent finishes.
    pub commands: Vec<String>,
    /// A named `[agents.<name>]` entry; `None` routes by `role` as before.
    pub agent: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SubagentResult {
    pub agent: AgentId,
    pub ok: bool,
    pub ret: Option<Value>,
    pub summary: String,
    /// Use 12: `Some(true)` when the return answers the brief; `None` for a reviewer.
    pub verified: Option<bool>,
    pub session: SessionId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Queued,
    Running,
    Done,
    Failed,
    Interrupted,
}

impl AgentState {
    pub fn label(self) -> &'static str {
        match self {
            AgentState::Queued => "queued",
            AgentState::Running => "running",
            AgentState::Done => "done",
            AgentState::Failed => "failed",
            AgentState::Interrupted => "interrupted",
        }
    }

    pub fn active(self) -> bool {
        matches!(self, AgentState::Queued | AgentState::Running)
    }
}

#[derive(Clone, Debug)]
pub struct AgentRow {
    pub agent: AgentId,
    pub role: Role,
    pub task: Option<TaskId>,
    pub state: AgentState,
    pub model: Option<String>,
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    /// The last tool the agent started, as `verb target`.
    pub activity: String,
    pub session: SessionId,
}

/// Role prompts and preloaded skills; `06-memory-skills/02-skills` implements it.
pub trait RolePrompts: Send + Sync {
    fn prompt(&self, role: Role) -> Option<String>;
    /// `(skill name, body)` pairs.
    fn preload(&self, role: Role) -> Vec<(String, String)>;
    /// `(skill name, body)` of each named skill that exists and is enabled; for an agent entry's `skills`.
    fn skill_bodies(&self, _names: &[String]) -> Vec<(String, String)> {
        Vec::new()
    }
}

pub struct RolePromptsSlot(pub Arc<dyn RolePrompts>);

/// The plan 7 line for a role, used while the slot holds none.
pub fn builtin_prompt(role: Role, explore: bool) -> &'static str {
    match (role, explore) {
        (Role::Worker, true) => "You are an explorer. Read and search to answer the brief; you cannot edit. Return the files, snippets with file:line, and a summary of at most 150 words. If you are blocked or the task needs something outside your brief, call message instead of guessing.",
        (Role::Worker, false) => "You are a worker. Do the clear, easy task in the brief. Read and search; edit and write only inside your write set. Return the files changed, the check output and a summary of at most 100 words. If you are blocked or the task needs something outside your brief, call message instead of guessing.",
        // [SOT:prompt:implementor-block] The naming and structure block ends this line and the role file.
        (Role::Implementor, _) => "You are an implementor. Do the task in the brief, including the hard parts a worker does not take. Read and search; edit and write only inside your write set. Return the files changed, the check output and a summary of at most 100 words. If you are blocked or the task needs something outside your brief, call message instead of guessing. Naming and structure: name things by what they mean in this project's domain, and search for the name first; do not add an exported name that already exists elsewhere in the repo. Put one comment line above each new definition saying why it exists. Keep files under about 1,000 lines; split by responsibility before crossing it. In TypeScript use no `any` and give ids their own types, not plain `string`. Search text first; use the code index for callers, callees and whether a name is already taken.",
        (Role::Reviewer, _) => "You are a reviewer. Review the finished work against the requirements in the brief with read, search and the check commands. Return approved yes or no and the issues, each with a severity and file:line. If you are blocked or the task needs something outside your brief, call message instead of guessing.",
        (Role::Orchestrator, _) => "You are the orchestrator. You talk to the user, plan, dispatch subagents and integrate what they return. Open agent messages are listed under agents; answer with message.",
        (Role::Utility, _) => "You are the utility model. You do short mechanical jobs such as commit messages and summaries.",
    }
}

/// The agent section: results nobody awaited, rendered for the next orchestrator turn.
struct AgentsPart(Arc<Manager>);

impl TurnPart for AgentsPart {
    fn section(&self) -> DynamicSection {
        DynamicSection::Agents
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            if t.role != Role::Orchestrator {
                return None;
            }
            let results = self.0.take_unclaimed();
            (!results.is_empty()).then(|| manager::inbox_text(&results))
        })
    }
}

/// Keeps the manager's view of the live orchestrator turn: the IO a spawn builds on.
struct Binder(Arc<Manager>);

impl CallGuard for Binder {
    fn before_call<'a>(&'a self, session: &'a SessionId, io: &'a TurnIo) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if !self.0.is_agent_session(session) {
                self.0.bind_io(io);
            }
            Ok(())
        })
    }
}

/// Tracks the turn state and each agent's activity.
struct ManagerHook(Arc<Manager>);

impl Hook for ManagerHook {
    fn name(&self) -> &str {
        "subagents"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::UserPrompt | HookKind::TurnEnd | HookKind::PreTool)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::UserPrompt { .. } => self.0.set_turn_active(true),
                HookEvent::TurnEnd { session, .. } if !self.0.is_agent_session(session) => {
                    self.0.set_turn_active(false);
                }
                HookEvent::PreTool { session, tool, input, .. } => self.0.note_activity(session, tool, input),
                _ => {}
            }
            HookReply::default()
        })
    }
}

/// The registry as the engine's commands, binding the manager to the engine on the first call.
struct BindCommands {
    inner: Arc<Registry>,
    manager: Arc<Manager>,
}

impl Commands for BindCommands {
    fn run<'a>(&'a self, name: &'a str, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        self.manager.bind_shared(cx.shared());
        self.inner.run(name, args, cx)
    }

    fn route(&self, name: &str, args: &str) -> (String, String) {
        self.inner.route(name, args)
    }

    fn started<'a>(&'a self, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        self.manager.bind_shared(cx.shared());
        self.inner.started(cx)
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        self.manager.bind_shared(cx.shared());
        self.inner.menu(act, cx)
    }
}

/// Fills the display registry: a new agent shows its `id_prefix` or its base's initial.
fn register_prefixes(settings: &crate::config::Settings) {
    for name in crate::agents::defined(settings) {
        let Ok(entry) = crate::agents::resolve(&name, settings) else { continue };
        let set = crate::agents::def_of(&name, settings).ok().flatten().is_some_and(|d| d.id_prefix.is_some());
        if set || crate::agents::Base::parse(&name).is_none() {
            display::register_prefix(&name, entry.id_prefix);
        }
    }
}

/// Wiring: the manager, the `spawn` tool, the runner, the lease check, `/agents`.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    register_prefixes(&p.settings);
    let manager = Manager::new(p.settings.config.subagents.max.max(1) as usize);
    if let Some(db) = b.db() {
        manager.seed(db);
    }
    if let Some(gate) = b.get::<crate::gate::GateBridge>() {
        gate.set_lease(manager.leases());
    }
    if let Some(state) = b.get::<crate::workflow::WorkflowState>() {
        state.set_runner(Arc::new(SubagentRunner::new(manager.clone())));
    }
    b.tools(Arc::new(SpawnTools::new(manager.clone()).with_settings(&p.settings)));
    b.turn_part(Arc::new(AgentsPart(manager.clone())));
    if let Some(mailbox) = b.get::<crate::mailbox::Mailbox>() {
        mailbox.add_responders(Arc::new(crate::message_tool::WaiterProbe::new(manager.clone())));
        b.tools(Arc::new(crate::message_tool::MessageTools::new((*mailbox).clone(), manager.clone())));
        b.turn_part(Arc::new(crate::message_tool::MessagesPart::new((*mailbox).clone(), p.settings.workflow.agents.clone())));
    }
    b.call_guard(Arc::new(Binder(manager.clone())));
    b.hook(Arc::new(ManagerHook(manager.clone())));
    let mut skipped = Vec::new();
    if let Some(registry) = b.get::<Registry>() {
        registry.register(Arc::new(AgentsCommand::new(manager.clone(), p.home.root().to_path_buf(), p.project.root.clone())));
        skipped = slash::register(&registry, &p.settings, &manager);
        b.commands(Arc::new(BindCommands { inner: registry, manager: manager.clone() }));
    }
    if !skipped.is_empty() {
        b.put(Arc::new(slash::Skipped(std::sync::Mutex::new(skipped))));
    }
    b.put(manager);
    hook_agent::register(b, p);
}
