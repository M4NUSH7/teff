//! The manager: the cap and its queue, detached runs, addressing, and the inbox of results
//! nobody awaited.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use serde_json::Value;
use teff_gate::ask::Use;
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};
use teff_provider::StopReason;
use teff_provider::fallback::ModelKey;
use teff_store::{Db, new_id, now_ms, rows};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};

use super::display::{Known, display_id, initial_of, stable_id};
use super::{
    AgentRow, AgentState, Leases, RolePromptsSlot, SpawnRequest, SubRole, SubagentResult, brief, builtin_prompt,
    label_of, returns,
};
use crate::agent::{Agent, AgentSpec, InboxSender};
use crate::agents::{self, Access, AgentDef, AgentError, Base, EffectiveAgent, ReturnShape};
use crate::context::{Prefix, PrefixPiece, SessionInfo};
use crate::contract::Halt;
use crate::engine::{Shared, TurnIo, Turn, enum_str, wait_cancel};
use crate::hooks::HookEvent;
use crate::links::{self, Link, Origin, Relation};
use crate::models::AgentModels;
use crate::skills::{RoleDefs, SkillSet, Skills};
use crate::protocol::{AgentId, ContextCategory, Event, OutputStyle, Role, SessionId, TaskId, TextKind};
use crate::tool::{AgentInfo, ToolCx, WriteSet};

/// How long `stop_all` waits for detached runs in total before aborting the rest.
const STOP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// What a spawn builds on: the engine's shared state and the turn's IO.
#[derive(Clone)]
pub struct SpawnCx {
    shared: Arc<Shared>,
    io: Arc<TurnIo>,
    parent: SessionId,
    /// The tool call that spawned the agent; `None` for plan-run spawns.
    tool_call_id: Option<String>,
    /// A unit worktree the agent reads and never writes (the reviewer of a unit, 22/06).
    read_root: Option<PathBuf>,
    /// The USD cap of an entry that sets neither `budget_usd` nor `budget_tokens`.
    default_budget_usd: Option<f64>,
}

impl SpawnCx {
    /// The agent's ToolCx root is `root`, read-only: no write set is bound to it.
    pub fn reading(mut self, root: PathBuf) -> Self {
        self.read_root = Some(root);
        self
    }

    /// Caps the agent at `usd` when its entry sets no budget of its own.
    pub fn with_default_budget(mut self, usd: f64) -> Self {
        self.default_budget_usd = Some(usd);
        self
    }
}

/// A started agent whose result has not been awaited yet.
pub struct Pending {
    pub agent: AgentId,
    rx: oneshot::Receiver<SubagentResult>,
}

impl Pending {
    /// The result; a task that vanished is a failed one.
    pub async fn result(mut self) -> SubagentResult {
        self.wait().await
    }

    /// As [`Pending::result`], once: the receiver is spent afterwards.
    pub async fn wait(&mut self) -> SubagentResult {
        match (&mut self.rx).await {
            Ok(r) => r,
            Err(_) => SubagentResult {
                session: SessionId(String::new()),
                agent: self.agent.clone(),
                ok: false,
                ret: None,
                summary: "the agent task ended without a result".into(),
                verified: None,
            },
        }
    }

    /// Stops waiting. A result that already landed goes to the inbox; true: the agent is still
    /// running and its result will go there.
    pub fn abandon(mut self, manager: &Manager) -> bool {
        self.rx.close();
        match self.rx.try_recv() {
            Ok(result) => {
                manager.lock().unclaimed.push(result);
                false
            }
            Err(_) => true,
        }
    }
}

struct Record {
    id: AgentId,
    kind: SubRole,
    task: Option<TaskId>,
    parent: SessionId,
    session: SessionId,
    state: AgentState,
    model: Option<String>,
    started_ms: Option<i64>,
    ended_ms: Option<i64>,
    activity: String,
    cancel: watch::Sender<bool>,
    inbox: InboxSender,
    io: Arc<TurnIo>,
    /// Kept after the run for follow-ups; `None` while a run holds it.
    agent: Option<Agent>,
    last: Option<SubagentResult>,
    goal: String,
    write_set: WriteSet,
    /// The entry the agent runs under, fixed at spawn and never read from the config again.
    resolved: Arc<EffectiveAgent>,
    /// Set when the entry names its own models or effort.
    scope: Option<AgentModels>,
    /// Fires to drop the agent run without grace (a kill).
    kill: watch::Sender<bool>,
    /// Set by the deviation gate or `kill`: why the agent was stopped or killed.
    halt: Option<Halt>,
}

/// Releases an agent's lease when dropped, so a panic in a run cannot leak it.
struct LeaseGuard {
    leases: Arc<Leases>,
    id: AgentId,
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.leases.release(&self.id);
    }
}

/// Parks results in the inbox when dropped with any left, so a cancelled caller loses none.
struct ParkOnDrop<'a> {
    manager: &'a Manager,
    done: Vec<SubagentResult>,
    rest: Vec<Pending>,
}

impl Drop for ParkOnDrop<'_> {
    fn drop(&mut self) {
        self.manager.park(std::mem::take(&mut self.done));
        for p in self.rest.drain(..) {
            p.abandon(self.manager);
        }
    }
}

/// What a follow-up run of a finished agent needs.
struct Follow {
    id: AgentId,
    kind: SubRole,
    /// The `returns` shape of the entry, fixed at its spawn.
    shape: ReturnShape,
    task: Option<TaskId>,
    parent: SessionId,
    session: SessionId,
    goal: String,
    write_set: WriteSet,
    agent: Agent,
    io: Arc<TurnIo>,
    shared: Arc<Shared>,
    text: String,
    scope: Option<AgentModels>,
}

#[derive(Default)]
struct State {
    records: Vec<Record>,
    runs: Vec<tokio::task::JoinHandle<()>>,
    stopping: bool,
    counters: HashMap<String, u32>,
    unclaimed: Vec<SubagentResult>,
    /// The model that wrote each task, for the independent reviewer.
    writers: HashMap<String, ModelKey>,
    last_writer: Option<ModelKey>,
    /// `(parent session, agent)` pairs already warned about a missing skill.
    warned: HashSet<(String, String)>,
    /// Fires when the latest spawned agent is ready, so admission follows spawn order.
    ready_tail: Option<futures_util::future::Shared<oneshot::Receiver<()>>>,
}

pub struct Manager {
    me: Weak<Manager>,
    sem: Arc<Semaphore>,
    leases: Arc<Leases>,
    state: Mutex<State>,
    shared: Mutex<Option<Weak<Shared>>>,
    io: Mutex<Option<Arc<TurnIo>>>,
    turn_active: AtomicBool,
    waiters: Arc<Mutex<HashMap<SessionId, u32>>>,
}

/// Counts one orchestrator call that waits on its agents; blocked agents see a responder while it lives.
pub struct WaitGuard {
    waiters: Arc<Mutex<HashMap<SessionId, u32>>>,
    session: SessionId,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let mut map = self.waiters.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = map.get_mut(&self.session) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                map.remove(&self.session);
            }
        }
    }
}

/// What one run ended with.
struct Exec {
    ok: bool,
    interrupted: bool,
    ret: Option<Value>,
    summary: String,
}

impl Exec {
    fn failed(summary: String) -> Self {
        Exec { ok: false, interrupted: false, ret: None, summary }
    }
}

struct Job {
    id: AgentId,
    kind: SubRole,
    /// The `returns` shape of the entry, fixed at spawn.
    shape: ReturnShape,
    task: Option<TaskId>,
    parent: SessionId,
    session: SessionId,
    shared: Arc<Shared>,
    io: Arc<TurnIo>,
    agent: Agent,
    brief: String,
    goal: String,
    write_set: WriteSet,
    kill: watch::Receiver<bool>,
    tx: oneshot::Sender<SubagentResult>,
    enqueued: Instant,
    /// Fires once the base commit is read and the inputs hash stored; the agent waits for it.
    ready: oneshot::Receiver<()>,
    scope: Option<AgentModels>,
    /// The unit worktree the writer works in, bound under its own session until the run ends.
    unit: Option<crate::tool::UnitRoot>,
    /// Load warnings emitted when the run starts, such as a listed skill that was not found.
    notes: Vec<String>,
}

impl Manager {
    pub fn new(max: usize) -> Arc<Self> {
        Arc::new_cyclic(|me| Manager {
            me: me.clone(),
            sem: Arc::new(Semaphore::new(max.max(1))),
            leases: Arc::new(Leases::single_writer()),
            state: Mutex::new(State::default()),
            shared: Mutex::new(None),
            io: Mutex::new(None),
            turn_active: AtomicBool::new(false),
            waiters: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn leases(&self) -> Arc<Leases> {
        self.leases.clone()
    }

    /// Starts the agent numbering after the ids earlier runs of this project used.
    pub fn seed(&self, db: &Db) {
        let ids: Vec<String> = db
            .read(|c| {
                let mut q = c.prepare("SELECT agent_id FROM subagent_runs")?;
                Ok(q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
            })
            .unwrap_or_default();
        let mut st = self.lock();
        for id in ids {
            let Some((label, n)) = id.rsplit_once('-') else { continue };
            let n = n.parse().unwrap_or(0);
            let seen = st.counters.entry(label.to_string()).or_insert(0);
            *seen = (*seen).max(n);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    // -------------------------------------------------------------------------------
    // Binding to the engine

    pub fn bind_shared(&self, shared: &Arc<Shared>) {
        *self.shared.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::downgrade(shared));
    }

    pub(super) fn bind_io(&self, io: &TurnIo) {
        let (_keep, never) = watch::channel(false);
        *self.io.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(io.child(AgentId(String::new()), never)));
    }

    pub(super) fn is_agent_session(&self, session: &SessionId) -> bool {
        self.lock().records.iter().any(|r| r.session == *session)
    }

    pub(super) fn set_turn_active(&self, on: bool) {
        self.turn_active.store(on, Ordering::SeqCst);
    }

    /// The spawn context of a turn that has a `Turn` in hand.
    pub fn cx_of(&self, t: &Turn<'_>) -> SpawnCx {
        self.bind_shared(t.shared());
        let (_keep, never) = watch::channel(false);
        SpawnCx {
            shared: t.shared().clone(),
            io: Arc::new(t.io().child(AgentId(String::new()), never)),
            parent: t.session().clone(),
            tool_call_id: None,
            read_root: None,
            default_budget_usd: None,
        }
    }

    /// The spawn context of a tool call; `None` before the engine has bound the manager.
    pub fn cx_of_tool(&self, cx: &ToolCx) -> Option<SpawnCx> {
        let shared = self.shared.lock().unwrap_or_else(|p| p.into_inner()).as_ref()?.upgrade()?;
        let io = self.io.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        Some(SpawnCx { shared, io, parent: cx.session.clone(), tool_call_id: Some(cx.call.0.clone()), read_root: None, default_budget_usd: None })
    }

    /// The spawn context of a session by id, as `cx_of_tool` builds it with no tool call; `None` before the engine has bound the manager.
    pub fn cx_of_session(&self, session: &SessionId) -> Option<SpawnCx> {
        let shared = self.shared.lock().unwrap_or_else(|p| p.into_inner()).as_ref()?.upgrade()?;
        let io = self.io.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        Some(SpawnCx { shared, io, parent: session.clone(), tool_call_id: None, read_root: None, default_budget_usd: None })
    }

    // -------------------------------------------------------------------------------
    // Spawning

    /// Runs one agent to its result. Dropping the future does not stop the agent.
    pub async fn run(&self, t: &Turn<'_>, req: SpawnRequest) -> SubagentResult {
        self.submit(self.cx_of(t), req).result().await
    }

    /// The requests concurrently under the cap; results in request order.
    pub async fn run_many(&self, t: &Turn<'_>, reqs: Vec<SpawnRequest>) -> Vec<SubagentResult> {
        let cx = self.cx_of(t);
        let rest: Vec<Pending> = reqs.into_iter().map(|r| self.submit(cx.clone(), r)).collect();
        let mut held = ParkOnDrop { manager: self, done: Vec::with_capacity(rest.len()), rest };
        while !held.rest.is_empty() {
            let result = held.rest[0].wait().await;
            held.rest.remove(0);
            held.done.push(result);
        }
        std::mem::take(&mut held.done)
    }

    /// Puts results nobody will await into the inbox.
    pub fn park(&self, results: Vec<SubagentResult>) {
        if !results.is_empty() {
            self.lock().unclaimed.extend(results);
        }
    }

    /// Builds the agent, stores its rows and starts its task; the agent queues behind the cap.
    pub fn submit(&self, cx: SpawnCx, req: SpawnRequest) -> Pending {
        let me = self.me.upgrade().expect("the manager is alive while it is used");
        let SpawnCx { shared, io, parent, tool_call_id, read_root, default_budget_usd } = cx;
        if self.lock().stopping {
            return refused(AgentId(format!("{}-0", req.role.label())), "the engine is shutting down; next: wait for the session to end");
        }
        // An agent's own session never starts another agent.
        if self.is_agent_session(&parent) {
            return refused(
                AgentId(format!("{}-0", req.agent.as_deref().unwrap_or(req.role.label()))),
                "agents run at depth 1: an agent never starts another agent; return your findings to the lead instead",
            );
        }
        // The entry is resolved once here, clamped to its base ceiling, and kept with the run.
        let (kind, mut entry, def) = match entry_for(&shared, &req) {
            Ok(found) => found,
            Err(why) => return refused(AgentId(format!("{}-0", req.agent.as_deref().unwrap_or(req.role.label()))), &why),
        };
        if entry.budget_usd.is_none() && entry.budget_tokens.is_none() {
            Arc::make_mut(&mut entry).budget_usd = default_budget_usd;
        }
        let extra = match role_blocks(&shared, kind, &entry, def.as_ref()) {
            Ok(extra) => extra,
            Err(why) => return refused(AgentId(format!("{}-0", entry.name)), &why),
        };
        let scope = def.as_ref().and_then(|d| {
            let models = d.models.as_ref().is_some_and(|m| !m.is_empty());
            (models || d.effort.is_some()).then(|| AgentModels {
                agent: entry.name.clone(),
                models: entry.models.clone(),
                effort: d.effort.as_deref().and_then(AgentModels::parse_effort),
            })
        });
        let role = kind.role();
        let session = SessionId(new_id());
        let existing: Vec<SessionId> = {
            let mut all: Vec<SessionId> = shared
                .db
                .read(|c| {
                    let mut stmt = c.prepare("SELECT id FROM sessions")?;
                    let found = stmt.query_map([], |r| r.get::<_, String>(0))?;
                    Ok(found.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().map(SessionId).collect())
                })
                .unwrap_or_default();
            for r in &self.lock().records {
                if !all.contains(&r.session) {
                    all.push(r.session.clone());
                }
            }
            all.push(parent.clone());
            all
        };
        // [SOT:agent:stable-id] The stable id is fixed at spawn from the helper's own session id.
        let stable = stable_id(&entry.name, &session, &existing);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (kill_tx, kill_rx) = watch::channel(false);
        let writes = kind.writes();
        // The entry's `write` globs cut the brief's write set; the guard checks them per call.
        let access = Access::enforced(&entry, def.as_ref(), 1).map(Arc::new);
        let granted = match &access {
            Some(a) => a.narrow_write_set(&req.write_set),
            None => req.write_set.clone(),
        };
        let write_set = WriteSet { entries: if writes { granted.clone() } else { Vec::new() } };
        // A writer of a unit in worktree mode works in the unit's worktree: the binding of the parent session moves to the agent's own.
        let unit = crate::tool::bind_unit_root_for_child(&parent, &session, &write_set.entries).or_else(|| read_root.map(|root| crate::tool::bind_read_root(&session, root)));
        let agent_memory = shared.get::<crate::memory::MemoryStore>()
            .map(|store| brief::role_memories(&store, role)).unwrap_or_default();
        let brief_text = brief::render(&brief::BriefParts {
            goal: &req.goal,
            write_set: &write_set.entries,
            context: &req.context,
            checks: &req.checks,
            agent_memory: &agent_memory,
            commands: &req.commands,
            schema: returns::shape_text(entry.returns),
        });

        let (id, avoid) = {
            let mut st = self.lock();
            let n = st.counters.entry(entry.name.clone()).or_insert(0);
            *n += 1;
            let id = AgentId(format!("{}-{}", entry.name, n));
            let avoid = (kind == SubRole::Reviewer && shared.settings.workflow.review.independent_model)
                .then(|| {
                    req.task.as_ref().and_then(|t| st.writers.get(&t.0)).or(st.last_writer.as_ref()).cloned()
                })
                .flatten();
            (id, avoid)
        };
        let child = Arc::new(io.child(id.clone(), cancel_rx));

        let listed = def.as_ref().is_some_and(|d| d.skills.is_some());
        let skills = listed.then(|| entry.skills.clone());
        let info = AgentInfo { role, depth: 1, writes, mcp: entry.access.mcp.clone(), skills };
        let tools = tools_of(&shared, &info, &entry, access.as_deref());
        let tool_names: Vec<String> = tools.iter().map(|t| t.def().name.clone()).collect();
        let style = parent_style(&shared, &parent);
        let sinfo: SessionInfo = shared.session_info(&session, role, style);
        let mut prefix = shared.prefix_for(&sinfo, &tools);
        let set = shared.get::<SkillSet>().filter(|_| listed);
        if let Some(set) = &set {
            drop_full_index(&mut prefix, &set.get().index());
        }
        if !extra.is_empty() {
            prefix.pieces.push(PrefixPiece { category: ContextCategory::Instructions, tokens: crate::tokens::count(&extra) as u64 });
            prefix.project = if prefix.project.is_empty() { extra } else { format!("{}\n\n{extra}", prefix.project) };
        }
        let spec = AgentSpec {
            role,
            info,
            session: session.clone(),
            agent: Some(id.clone()),
            write_set: Some(Arc::new(write_set.clone())),
        };
        let mut agent = Agent::new(spec, prefix, tools, shared.clone());
        agent.set_entry(&entry, access);
        if let Some(key) = avoid {
            agent.avoid_model(key);
        }

        let model = match &scope {
            Some(own) => shared.models.current_for(role, own),
            None => shared.models.current(role),
        };
        let mut config = format!("{}|{}|{}", kind.label(), writes, tool_names.join(","));
        if entry.name != kind.label() {
            config.push_str(&format!("|{}", entry.name));
        }
        let ready = self.store_rows(&shared, &id, &session, &parent, &child, &stable, kind, &req, &brief_text, model.as_ref(), style, tool_call_id, config);
        if let Some(book) = shared.get::<crate::contract::ContractBook>() {
            let mut contract = crate::contract::Contract::from_request(&id, &parent, &SpawnRequest { write_set: granted, ..req.clone() }, &tool_names);
            contract.resolved = Some((*entry).clone());
            contract.deviation = Some(crate::contract::main_policy(&shared.settings).resolved(entry.deviation.as_ref()));
            book.register(contract);
        }
        let notes = set.map(|set| self.missing_skills(&parent, &entry, &set.get())).unwrap_or_default();
        let (tx, rx) = oneshot::channel();
        self.lock().records.push(Record {
            id: id.clone(),
            kind,
            task: req.task.clone(),
            parent: parent.clone(),
            session: session.clone(),
            state: AgentState::Queued,
            model: model.map(|m| m.to_string()),
            started_ms: None,
            ended_ms: None,
            activity: String::new(),
            cancel: cancel_tx,
            inbox: agent.inbox(),
            io: child.clone(),
            agent: None,
            last: None,
            goal: req.goal.clone(),
            write_set: write_set.clone(),
            resolved: entry.clone(),
            scope: scope.clone(),
            kill: kill_tx,
            halt: None,
        });
        let job = Job {
            id: id.clone(),
            kind,
            shape: entry.returns,
            task: req.task,
            parent,
            session,
            shared,
            io: child,
            agent,
            brief: brief_text,
            goal: req.goal,
            write_set,
            kill: kill_rx,
            tx,
            enqueued: Instant::now(),
            ready,
            scope,
            unit,
            notes,
        };
        self.track(tokio::spawn(me.drive(job)));
        Pending { agent: id, rx }
    }

    /// The load warnings for listed skills found in neither folder, once per agent per parent session.
    fn missing_skills(&self, parent: &SessionId, entry: &EffectiveAgent, skills: &Skills) -> Vec<String> {
        let found = |n: &String| skills.all().chain(skills.awaiting()).any(|s| &s.name == n);
        let missing: Vec<&String> = entry.skills.iter().filter(|n| !found(n)).collect();
        if missing.is_empty() || !self.lock().warned.insert((parent.0.clone(), entry.name.clone())) {
            return Vec::new();
        }
        let agent = &entry.name;
        missing.iter().map(|n| format!("{agent}: skill `{n}` not found in .teff/skills or ~/.teff/skills")).collect()
    }

    /// Keeps a detached run for `stop_all`, dropping finished ones; after shutdown began it is aborted.
    fn track(&self, handle: tokio::task::JoinHandle<()>) {
        let mut st = self.lock();
        if st.stopping {
            handle.abort();
            return;
        }
        st.runs.retain(|h| !h.is_finished());
        st.runs.push(handle);
    }

    /// Hands text left in an inbox back to the agent; a refusal (shutdown) is logged, not lost silently.
    fn redeliver(&self, id: &AgentId, left: Vec<String>) {
        let count = left.len();
        if let Err(e) = self.send(id, left.join("\n")) {
            // default taken: tracing is not a dependency of teff-core, so the warning goes to stderr
            eprintln!("warn: {count} message(s) to {} were dropped: {e}", id.0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn store_rows(
        &self,
        shared: &Arc<Shared>,
        id: &AgentId,
        session: &SessionId,
        parent: &SessionId,
        io: &Arc<TurnIo>,
        stable: &str,
        kind: SubRole,
        req: &SpawnRequest,
        brief_text: &str,
        model: Option<&ModelKey>,
        style: OutputStyle,
        tool_call_id: Option<String>,
        config: String,
    ) -> oneshot::Receiver<()> {
        let now = now_ms();
        let row = rows::Session {
            id: session.0.clone(),
            parent_id: Some(parent.0.clone()),
            role: enum_str(&kind.role()),
            agent_name: Some(id.0.clone()),
            provider: model.map(|m| m.provider.clone()),
            model: model.map(|m| m.model.clone()),
            title: None,
            mode: enum_str(&shared.mode()),
            output_style: enum_str(&style),
            created_at: now,
            updated_at: now,
            ended_at: None,
            handoff_from: None,
            handoff_doc: None,
        };
        let turn_id = format!("turn:{}:{}", parent.0, io.turn());
        let task_id = req.task.as_ref().map(|t| t.0.clone());
        let works_on = task_id.clone().unwrap_or_else(|| turn_id.clone());
        let brief_sha = crate::sha::sha256_hex(brief_text.as_bytes());
        let run = (
            id.0.clone(),
            session.0.clone(),
            parent.0.clone(),
            i64::from(io.turn()),
            kind.label().to_string(),
            task_id.clone(),
            brief_text.to_string(),
            brief_sha,
            crate::tokens::count(brief_text) as i64,
            tool_call_id,
        );
        let (failed_tx, failed_rx) = oneshot::channel::<String>();
        let name = id.0.clone();
        let stable = stable.to_string();
        let parent_id = parent.0.clone();
        let writer = matches!(kind, SubRole::Worker | SubRole::Implementor);
        // [SOT:agent:links-at-spawn] spawned-by and works-on links, with the brief hash in the run row.
        shared.db.submit(move |tx| {
            rows::insert_session(tx, &row)?;
            let mut previous = None;
            if writer && let Some(task) = &task_id {
                let mut stmt = tx.prepare(
                    "SELECT session_id, agent_id FROM subagent_runs
                     WHERE parent_session = ?1 AND task_id = ?2 AND role IN ('worker', 'implementor')
                     ORDER BY rowid DESC LIMIT 1",
                )?;
                let mut found = stmt.query(rusqlite::params![parent_id, task])?;
                if let Some(r) = found.next()? {
                    previous = Some((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
                }
            }
            let inserted = tx.execute(
                "INSERT INTO subagent_runs (agent_id, session_id, parent_session, turn, role, task_id, brief, brief_sha, brief_tokens, tool_call_id, attempt)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                   1 + (SELECT COUNT(*) FROM subagent_runs WHERE parent_session = ?3 AND task_id = ?6))",
                run,
            );
            if let Err(e) = inserted {
                let _ = failed_tx.send(format!("{name} was not recorded: {e}"));
                return Err(e.into());
            }
            let link = |rel: Relation, to: String| Link {
                from: stable.clone(),
                rel,
                to,
                origin: Origin::Recorded,
                evidence: Vec::new(),
                at: now,
            };
            links::add(tx, &link(Relation::SpawnedBy, turn_id))?;
            links::add(tx, &link(Relation::WorksOn, works_on))?;
            if let Some((old_session, old_agent)) = previous {
                let old_label = old_agent.rsplit_once('-').map_or(old_agent.as_str(), |(label, _)| label);
                let head = format!("agent:{old_label}:");
                let mut stmt = tx.prepare("SELECT from_id FROM links WHERE rel = 'spawned-by'")?;
                let found = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let ids = found.collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                let old = ids.into_iter().find(|from| {
                    from.strip_prefix(&head)
                        .is_some_and(|hex| hex.len() >= 8 && old_session.starts_with(hex))
                });
                if let Some(old) = old {
                    links::add(tx, &link(Relation::Supersedes, old))?;
                }
            }
            Ok(())
        });
        // [SOT:lineage:commits] inputs_hash = SHA-256 of brief, model, agent config and base commit; the base is read off the runtime and before the agent starts
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        // The base commit is read on a blocking thread per agent; ready is released in spawn order so the first spawned is admitted first.
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let previous = self.lock().ready_tail.replace(futures_util::FutureExt::shared(done_rx));
        let inputs = (brief_text.to_string(), model.map(ToString::to_string).unwrap_or_default(), config);
        let (hash_shared, hash_session) = (shared.clone(), session.0.clone());
        self.track(tokio::spawn(async move {
            let root = hash_shared.root.clone();
            let base = tokio::task::spawn_blocking(move || base_commit(&root)).await.unwrap_or_default();
            let hash = inputs_hash(&inputs.0, &inputs.1, &inputs.2, &base);
            hash_shared.db.submit(move |tx| {
                tx.execute("UPDATE subagent_runs SET inputs_hash = ?1 WHERE session_id = ?2", (hash, hash_session))?;
                Ok(())
            });
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            let _ = ready_tx.send(());
            let _ = done_tx.send(());
        }));
        let (shared, io, parent) = (shared.clone(), io.clone(), parent.clone());
        self.track(tokio::spawn(async move {
            let Ok(message) = failed_rx.await else { return };
            let row = rows::ErrorRow {
                id: new_id(),
                session_id: Some(parent.0),
                kind: "store".into(),
                code: None,
                message: message.clone(),
                context: None,
                created_at: now_ms(),
            };
            shared.db.submit(move |tx| rows::insert_error(tx, &row));
            io.emit(Event::Error { message }).await;
        }));
        ready_rx
    }

    // -------------------------------------------------------------------------------
    // The detached task

    async fn drive(self: Arc<Self>, job: Job) {
        let Job { id, kind, shape, task, parent, session, shared, io, mut agent, brief, goal, write_set, kill, tx, enqueued, ready, scope, unit, notes } = job;
        let _unit = unit;
        let _ = ready.await;
        for note in notes {
            io.emit(Event::Text { kind: TextKind::Finding, text: format!("warning: {note}"), done: true }).await;
        }
        let lease = LeaseGuard { leases: self.leases.clone(), id: id.clone() };
        let permit = self.admit(&io, &id, &session, kind, &task, &write_set).await;
        let Some(permit) = permit else {
            drop(lease);
            let result = SubagentResult {
                agent: id.clone(),
                ok: false,
                ret: None,
                summary: "interrupted".into(),
                verified: None,
                session: session.clone(),
            };
            io.emit(Event::SubagentStopped { agent: id.clone(), ok: false, summary: result.summary.clone() }).await;
            self.finish(&shared, &id, AgentState::Interrupted, &result, agent, &io, tx).await;
            return;
        };

        let queued_ms = enqueued.elapsed().as_millis() as i64;
        self.mark_running(&shared, &id, &session, queued_ms);
        shared
            .hooks
            .fire(&HookEvent::SubagentStart {
                session: parent.clone(),
                agent: id.clone(),
                role: kind.role(),
                brief: brief.clone(),
            })
            .await;
        io.emit(Event::SubagentStarted { agent: id.clone(), role: kind.role(), task: task.clone(), session: Some(session.clone()) }).await;

        let run = self.execute(&mut agent, &io, brief, shape, &write_set.entries);
        let mut killed = kill;
        let scoped = async {
            match scope {
                Some(own) => own.scope(run).await,
                None => run.await,
            }
        };
        // A kill drops the run without grace; a halt set during the run wins even if the run ended first.
        let exec = tokio::select! {
            exec = scoped => exec,
            () = wait_cancel(&mut killed) => Exec::failed("killed".into()),
        };
        let halt = self.lock().records.iter().find(|r| r.id == id).and_then(|r| r.halt.clone());
        let exec = match &halt {
            Some(h) => Exec { ok: false, interrupted: false, ret: None, summary: h.summary() },
            None => exec,
        };
        if halt.as_ref().is_some_and(|h| h.kill) {
            sweep(&session, &id).await;
        }
        agent.finish_turn(io.turn(), !exec.ok);
        let verified = if exec.ok && kind != SubRole::Reviewer { Some(verify(&shared, &goal, &exec.summary).await) } else { None };
        let result = SubagentResult {
            agent: id.clone(),
            ok: exec.ok,
            ret: exec.ret,
            summary: exec.summary,
            verified,
            session: session.clone(),
        };
        if kind.writes()
            && let Some(last) = agent.last_call()
        {
            let mut st = self.lock();
            if let Some(t) = &task {
                st.writers.insert(t.0.clone(), last.model.clone());
            }
            st.last_writer = Some(last.model.clone());
        }
        shared
            .hooks
            .fire(&HookEvent::SubagentStop {
                session: parent,
                agent: id.clone(),
                ok: result.ok,
                summary: result.summary.clone(),
            })
            .await;
        io.emit(Event::SubagentStopped { agent: id.clone(), ok: result.ok, summary: clip(&result.summary, 200) }).await;
        drop(lease);
        drop(permit);
        let state = if exec.interrupted {
            AgentState::Interrupted
        } else if result.ok {
            AgentState::Done
        } else {
            AgentState::Failed
        };
        self.finish(&shared, &id, state, &result, agent, &io, tx).await;
    }

    /// The lease, then a permit, queueing (and saying so once) behind either; `None`: the
    /// agent was stopped while it waited.
    async fn admit(
        &self,
        io: &TurnIo,
        id: &AgentId,
        session: &SessionId,
        kind: SubRole,
        task: &Option<TaskId>,
        write_set: &WriteSet,
    ) -> Option<OwnedSemaphorePermit> {
        let mut cancel = io.cancel_rx();
        let mut queued = false;
        if !self.leases.try_acquire(id, write_set) {
            queued = true;
            self.announce_queued(io, id, session, kind, task).await;
            tokio::select! {
                () = self.leases.acquire(id, write_set) => {}
                () = wait_cancel(&mut cancel) => return None,
            }
        }
        if let Ok(p) = self.sem.clone().try_acquire_owned() {
            return Some(p);
        }
        if !queued {
            self.announce_queued(io, id, session, kind, task).await;
        }
        tokio::select! {
            p = self.sem.clone().acquire_owned() => p.ok(),
            () = wait_cancel(&mut cancel) => None,
        }
    }

    async fn announce_queued(&self, io: &TurnIo, id: &AgentId, session: &SessionId, kind: SubRole, task: &Option<TaskId>) {
        io.emit(Event::SubagentQueued { agent: id.clone(), role: kind.role(), task: task.clone(), session: Some(session.clone()) }).await;
    }

    fn mark_running(&self, shared: &Arc<Shared>, id: &AgentId, session: &SessionId, queued_ms: i64) {
        let now = now_ms();
        if let Some(r) = self.lock().records.iter_mut().find(|r| r.id == *id) {
            r.state = AgentState::Running;
            r.started_ms = Some(now);
        }
        let session = session.0.clone();
        shared.db.submit(move |tx| {
            tx.execute("UPDATE subagent_runs SET started_at = ?1, queued_ms = ?2 WHERE session_id = ?3", (now, queued_ms, session))?;
            Ok(())
        });
    }

    /// One run with its one retry; the agent's reply is the return.
    async fn execute(&self, agent: &mut Agent, io: &TurnIo, brief: String, shape: ReturnShape, write_set: &[String]) -> Exec {
        let mut prompt = brief;
        let mut retried = false;
        loop {
            let outcome = match agent.run(prompt, io).await {
                Ok(o) => o,
                Err(e) => return Exec::failed(e.to_string()),
            };
            if outcome.cancelled || io.cancelled() {
                return Exec { ok: false, interrupted: true, ret: None, summary: "interrupted".into() };
            }
            if matches!(&outcome.stop, StopReason::Other(s) if s == "error") {
                return Exec::failed("the model call failed".into());
            }
            if matches!(&outcome.stop, StopReason::Other(s) if s == "budget") {
                return Exec::failed(outcome.text);
            }
            match returns::validate_shape(shape, &outcome.text) {
                Ok(mut ret) => {
                    let roots = place_roots(&agent.shared().root, agent.session(), write_set);
                    let changed = if has_files_changed(&ret) { changed_paths(agent) } else { Vec::new() };
                    let (missing, total) = mark_unfound(&roots, &changed, &mut ret);
                    let mut summary = returns::summary(&ret);
                    if missing > 0 {
                        summary = format!("{summary}; {missing} of {total} locations were not found");
                        if let Some(field) = ret.get_mut("summary") {
                            *field = Value::String(summary.clone());
                        }
                    }
                    return Exec { ok: true, interrupted: false, summary, ret: Some(ret) };
                }
                Err(e) if !retried => {
                    retried = true;
                    prompt = returns::retry_prompt(shape, &e);
                }
                Err(e) => return Exec::failed(returns::dropped_summary(shape, &e)),
            }
        }
    }

    /// Stores the end state, hands the result to whoever awaits it (else the inbox), and runs
    /// the follow-up for anything sent while the agent was finishing.
    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        shared: &Arc<Shared>,
        id: &AgentId,
        state: AgentState,
        result: &SubagentResult,
        agent: Agent,
        io: &Arc<TurnIo>,
        tx: oneshot::Sender<SubagentResult>,
    ) {
        let now = now_ms();
        self.cancel_messages(Some(shared), id);
        let model = agent.last_call().map(|l| l.model.clone());
        let (left, session, undelivered) = {
            let mut st = self.lock();
            let Some(r) = st.records.iter_mut().find(|r| r.id == *id) else { return };
            r.state = state;
            r.ended_ms = Some(now);
            if let Some(m) = &model {
                r.model = Some(m.to_string());
            }
            r.last = Some(result.clone());
            let left = r.inbox.take();
            r.agent = Some(agent);
            let session = r.session.clone();
            // An undelivered result joins the inbox under the lock that ends the record, so a waiter sees one or the other.
            let undelivered = tx.send(result.clone()).is_err();
            if undelivered {
                st.unclaimed.push(result.clone());
            }
            (left, session, undelivered)
        };
        let (ret, ret_tokens) = match &result.ret {
            Some(v) => (Some(v.to_string()), Some(crate::tokens::count(&v.to_string()) as i64)),
            None => (None, None),
        };
        let (ok, verified) = (i64::from(result.ok), result.verified.map(i64::from));
        let session_id = session.0;
        shared.db.submit(move |tx| {
            tx.execute(
                "UPDATE subagent_runs SET ret = ?1, ret_tokens = ?2, ok = ?3, verified = ?4, ended_at = ?5 WHERE session_id = ?6",
                (ret, ret_tokens, ok, verified, now, session_id.clone()),
            )?;
            tx.execute(
                "UPDATE sessions SET ended_at = ?1, updated_at = ?1,
                   provider = COALESCE(?2, provider), model = COALESCE(?3, model) WHERE id = ?4",
                (now, model.as_ref().map(|m| m.provider.clone()), model.as_ref().map(|m| m.model.clone()), session_id.clone()),
            )?;
            // A helper's memory writes carry made-by its turn.
            let written: Vec<(String, i64)> = {
                let mut stmt = tx.prepare(
                    "SELECT memory_id, turn FROM memory_ledger WHERE session_id = ?1 AND turn IS NOT NULL",
                )?;
                let found = stmt.query_map([session_id.as_str()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?;
                found.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (memory, turn) in written {
                links::add(
                    tx,
                    &Link {
                        from: format!("mem:{memory}"),
                        rel: Relation::MadeBy,
                        to: format!("turn:{session_id}:{turn}"),
                        origin: Origin::Recorded,
                        evidence: Vec::new(),
                        at: now,
                    },
                )?;
            }
            Ok(())
        });
        if undelivered {
            self.announce(id, io).await;
        }
        if !left.is_empty() {
            self.redeliver(id, left);
        }
    }

    /// A result nobody awaits goes to the inbox; the user hears of it when no turn runs.
    async fn unclaimed(&self, result: SubagentResult, io: &TurnIo) {
        let id = result.agent.clone();
        self.lock().unclaimed.push(result);
        self.announce(&id, io).await;
    }

    /// Tells the user that a finished agent's result waits in the inbox, when no turn runs.
    async fn announce(&self, id: &AgentId, io: &TurnIo) {
        if !self.turn_active.load(Ordering::SeqCst) {
            io.emit(Event::Status {
                role: Role::Orchestrator,
                task: None,
                verb: "finished".into(),
                target: format!("{} (result waits for your next prompt)", id.0),
                reason: None,
            })
            .await;
        }
    }

    // -------------------------------------------------------------------------------
    // Addressing

    /// A running agent gets the text before its next model call; a finished one runs a
    /// follow-up with it.
    pub fn send(&self, agent: &AgentId, text: String) -> Result<(), String> {
        let me = self.me.upgrade().ok_or("the manager is gone")?;
        let shared = self.shared().ok_or("the engine is gone")?;
        let follow_shared = shared.clone();
        let follow = {
            let mut st = self.lock();
            if st.stopping { return Err("the engine is shutting down".into()); }
            let Some(r) = st.records.iter_mut().find(|r| r.id == *agent) else {
                return Err(format!("no agent {}", agent.0));
            };
            if r.state.active() {
                r.inbox.send(text);
                return Ok(());
            }
            if r.started_ms.is_none() {
                return Err(format!("{} never started", agent.0));
            }
            if r.halt.as_ref().is_some_and(|h| h.kill) {
                return Err(format!("{} was killed", agent.0));
            }
            r.halt = None;
            let Some(kept) = r.agent.take() else {
                return Err(format!("{} is still stopping", agent.0));
            };
            r.state = AgentState::Queued;
            let follow = Follow {
                id: r.id.clone(),
                kind: r.kind,
                shape: r.resolved.returns,
                task: r.task.clone(),
                parent: r.parent.clone(),
                session: r.session.clone(),
                goal: r.goal.clone(),
                write_set: r.write_set.clone(),
                agent: kept,
                io: r.io.clone(),
                shared,
                text,
                scope: r.scope.clone(),
            };
            r.cancel.send_replace(false);
            follow
        };
        if let Some(book) = follow_shared.get::<crate::contract::ContractBook>() {
            book.clear_halt(agent);
        }
        self.track(tokio::spawn(async move { me.follow_up(follow).await }));
        Ok(())
    }

    pub(crate) fn shared(&self) -> Option<Arc<Shared>> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner()).as_ref().and_then(Weak::upgrade)
    }

    /// One more run of a finished agent, under its lease and the cap like the first.
    async fn follow_up(self: Arc<Self>, follow: Follow) {
        let Follow { id, kind, shape, task, parent, session, goal, write_set, mut agent, io, shared, text, scope } = follow;
        let lease = LeaseGuard { leases: self.leases.clone(), id: id.clone() };
        let permit = self.admit(&io, &id, &session, kind, &task, &write_set).await;
        let mut cancelled = permit.is_none();
        let (mut failed, mut ret, mut verified) = (false, None, None);
        let mut summary = "interrupted".to_string();
        if let Some(permit) = permit {
            self.mark_follow_running(&id);
            shared
                .hooks
                .fire(&HookEvent::SubagentStart {
                    session: parent.clone(),
                    agent: id.clone(),
                    role: kind.role(),
                    brief: text.clone(),
                })
                .await;
            io.emit(Event::SubagentStarted { agent: id.clone(), role: kind.role(), task: task.clone(), session: Some(session.clone()) }).await;
            let run = agent.run(format!("message from the user: {text}"), &io);
            let outcome = match scope {
                Some(own) => own.scope(run).await,
                None => run.await,
            };
            agent.finish_turn(io.turn(), outcome.is_err());
            cancelled = outcome.as_ref().is_ok_and(|o| o.cancelled) || io.cancelled();
            let halt = self.lock().records.iter().find(|r| r.id == id).and_then(|r| r.halt.clone());
            if let Some(h) = &halt {
                cancelled = false;
                if h.kill {
                    sweep(&session, &id).await;
                }
            }
            ret = match &outcome {
                Ok(o) if !cancelled && halt.is_none() => returns::validate_shape(shape, &o.text).ok(),
                _ => None,
            };
            failed = !cancelled && ret.is_none();
            if let Some(v) = &ret {
                summary = returns::summary(v);
                if kind != SubRole::Reviewer {
                    verified = Some(verify(&shared, &goal, &summary).await);
                }
            } else if failed {
                summary = halt.map_or_else(|| "the follow-up returned no valid result".to_string(), |h| h.summary());
            }
            shared
                .hooks
                .fire(&HookEvent::SubagentStop {
                    session: parent,
                    agent: id.clone(),
                    ok: ret.is_some(),
                    summary: summary.clone(),
                })
                .await;
            drop(permit);
        }
        io.emit(Event::SubagentStopped { agent: id.clone(), ok: ret.is_some(), summary: clip(&summary, 200) }).await;
        drop(lease);
        self.cancel_messages(Some(&shared), &id);
        let (left, replaced) = {
            let mut st = self.lock();
            let Some(r) = st.records.iter_mut().find(|r| r.id == id) else { return };
            r.state = match (cancelled, failed) {
                (true, _) => AgentState::Interrupted,
                (false, true) => AgentState::Failed,
                (false, false) => AgentState::Done,
            };
            r.ended_ms = Some(now_ms());
            let replaced = ret.map(|v| {
                let mut result = r.last.clone().unwrap_or(SubagentResult {
                    agent: id.clone(),
                    ok: true,
                    ret: None,
                    summary: String::new(),
                    verified: None,
                    session: r.session.clone(),
                });
                result.ok = true;
                result.summary = returns::summary(&v);
                result.ret = Some(v);
                result.verified = verified;
                r.last = Some(result.clone());
                result
            });
            let left = r.inbox.take();
            r.agent = Some(agent);
            (left, replaced)
        };
        if let Some(result) = replaced {
            self.store_return(&result);
            self.unclaimed(result, &io).await;
        }
        if !left.is_empty() {
            self.redeliver(&id, left);
        }
    }

    fn mark_follow_running(&self, id: &AgentId) {
        if let Some(r) = self.lock().records.iter_mut().find(|r| r.id == *id) {
            r.state = AgentState::Running;
        }
    }

    fn store_return(&self, result: &SubagentResult) {
        let Some(shared) = self.shared() else { return };
        let ret = result.ret.as_ref().map(Value::to_string);
        let tokens = ret.as_ref().map(|r| crate::tokens::count(r) as i64);
        let (verified, session) = (result.verified.map(i64::from), result.session.0.clone());
        shared.db.submit(move |tx| {
            tx.execute(
                "UPDATE subagent_runs SET ret = ?1, ret_tokens = ?2, verified = ?3 WHERE session_id = ?4",
                (ret, tokens, verified, session),
            )?;
            Ok(())
        });
    }

    /// Stops that agent only. False: it is not queued or running.
    pub fn interrupt(&self, agent: &AgentId) -> bool {
        let stopped = {
            let mut st = self.lock();
            st.records.iter_mut().find(|r| r.id == *agent && r.state.active()).map(|r| {
                r.state = AgentState::Interrupted;
                r.cancel.send_replace(true);
            })
        };
        if stopped.is_some() {
            self.cancel_messages(None, agent);
        }
        stopped.is_some()
    }

    /// Kills that agent after unapproved deviations: abort, sweep its processes, record why. False: not active.
    pub fn kill(&self, id: &AgentId, why: &str) -> bool {
        self.halt(id, Halt { why: why.to_string(), kill: true })
    }

    /// Applies the gate's verdict to a queued or running agent: a stop cancels it with grace, a kill drops its run.
    /// The run ends as failed with `stopped: ...` or `killed: ...` and no follow-up. False: it is not active.
    pub fn halt(&self, id: &AgentId, halt: Halt) -> bool {
        let found = {
            let mut st = self.lock();
            st.records.iter_mut().find(|r| r.id == *id && r.state.active()).map(|r| {
                let kill = halt.kill;
                r.halt = Some(halt);
                if kill {
                    r.kill.send_replace(true);
                }
                r.cancel.send_replace(true);
            })
        };
        if found.is_some() {
            self.cancel_messages(None, id);
        }
        found.is_some()
    }

    // [SOT:subagents:release] Stop detached runs before releasing agents, their shared state and event senders.
    pub async fn stop_all(&self) {
        let stopped: Vec<AgentId> = {
            let mut st = self.lock();
            st.stopping = true;
            st.records
                .iter_mut()
                .filter(|r| r.state.active())
                .map(|r| {
                    r.state = AgentState::Interrupted;
                    r.cancel.send_replace(true);
                    r.id.clone()
                })
                .collect()
        };
        for agent in &stopped {
            self.cancel_messages(None, agent);
        }
        let runs = std::mem::take(&mut self.lock().runs);
        let deadline = tokio::time::Instant::now() + STOP_DEADLINE;
        for mut run in runs {
            if tokio::time::timeout_at(deadline, &mut run).await.is_err() {
                run.abort();
            }
        }
        self.lock().records.clear();
        self.io.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    /// True once the agent's result exists, whether or not anyone has read it yet.
    pub fn has_result(&self, agent: &AgentId) -> bool {
        self.lock().records.iter().any(|r| r.id == *agent && r.last.is_some())
    }

    /// Results nobody awaited, oldest first; the inbox is emptied.
    pub fn take_unclaimed(&self) -> Vec<SubagentResult> {
        std::mem::take(&mut self.lock().unclaimed)
    }

    /// Running, then queued, then finished agents of this engine.
    pub fn snapshot(&self) -> Vec<AgentRow> {
        let st = self.lock();
        let mut rows: Vec<AgentRow> = st
            .records
            .iter()
            .map(|r| AgentRow {
                agent: r.id.clone(),
                role: r.kind.role(),
                task: r.task.clone(),
                state: r.state,
                model: r.model.clone(),
                started_ms: r.started_ms,
                ended_ms: r.ended_ms,
                activity: r.activity.clone(),
                session: r.session.clone(),
            })
            .collect();
        let rank = |s: AgentState| match s {
            AgentState::Running => 0,
            AgentState::Queued => 1,
            _ => 2,
        };
        rows.sort_by_key(|r| rank(r.state));
        rows
    }

    /// The agents of this engine with their sessions, for resolving a display id.
    pub fn known(&self) -> Vec<Known> {
        self.lock().records.iter().map(|r| Known { agent: r.id.clone(), session: r.session.clone() }).collect()
    }

    /// Every session of the tree: the agents' own and the sessions that spawned them.
    pub fn tree_sessions(&self) -> Vec<SessionId> {
        let st = self.lock();
        let mut all: Vec<SessionId> = Vec::new();
        for r in &st.records {
            for s in [&r.session, &r.parent] {
                if !all.contains(s) {
                    all.push(s.clone());
                }
            }
        }
        all
    }

    /// The display id of a listed agent, with the collision rule applied over the whole tree.
    pub fn display_of(&self, agent: &AgentId) -> Option<String> {
        let session = self.lock().records.iter().find(|r| r.id == *agent)?.session.clone();
        Some(display_id(initial_of(label_of(agent)), &session, &self.tree_sessions()))
    }

    /// The last tool an agent started, as `verb target`.
    pub(super) fn note_activity(&self, session: &SessionId, tool: &str, input: &Value) {
        let target = ["path", "command", "pattern", "query", "goal"]
            .iter()
            .find_map(|k| input.get(k).and_then(Value::as_str))
            .unwrap_or("");
        let line = clip(&format!("{tool} {target}").trim().replace('\n', " "), 80);
        if let Some(r) = self.lock().records.iter_mut().find(|r| r.session == *session) {
            r.activity = line;
        }
    }

    /// The entry an agent runs under, as resolved at its spawn.
    pub fn resolved_of(&self, agent: &AgentId) -> Option<Arc<EffectiveAgent>> {
        self.lock().records.iter().find(|r| r.id == *agent).map(|r| r.resolved.clone())
    }

    /// The goal an agent was given, for `/agents`.
    pub fn goal_of(&self, agent: &AgentId) -> Option<String> {
        self.lock().records.iter().find(|r| r.id == *agent).map(|r| r.goal.clone())
    }

    /// The orchestrator session that started the agent.
    pub fn parent_of(&self, agent: &AgentId) -> Option<SessionId> {
        self.lock().records.iter().find(|r| r.id == *agent).map(|r| r.parent.clone())
    }

    /// Text into a queued or running agent's inbox, delivered before its next model call.
    pub fn redirect(&self, agent: &AgentId, text: String) -> Result<(), String> {
        match self.lock().records.iter().find(|r| r.id == *agent && r.state.active()) {
            Some(r) => {
                r.inbox.send(text);
                Ok(())
            }
            None => Err(format!("{} is not running", agent.0)),
        }
    }

    /// Queued or running agents that `parent` started.
    pub fn active_count(&self, parent: &SessionId) -> usize {
        self.lock().records.iter().filter(|r| r.parent == *parent && r.state.active()).count()
    }

    /// Counts an orchestrator call that waits on its agents, so their blocking messages have a responder.
    pub fn waiter(&self, session: &SessionId) -> WaitGuard {
        *self.waiters.lock().unwrap_or_else(|p| p.into_inner()).entry(session.clone()).or_insert(0) += 1;
        WaitGuard { waiters: self.waiters.clone(), session: session.clone() }
    }

    pub fn has_waiter(&self, session: &SessionId) -> bool {
        self.waiters.lock().unwrap_or_else(|p| p.into_inner()).get(session).is_some_and(|n| *n > 0)
    }

    /// An agent that stopped no longer waits on anyone: its open messages are cancelled.
    fn cancel_messages(&self, shared: Option<&Arc<Shared>>, agent: &AgentId) {
        let shared = shared.cloned().or_else(|| self.shared());
        if let Some(mailbox) = shared.and_then(|s| s.get::<crate::mailbox::Mailbox>()) {
            mailbox.cancel_agent(agent);
        }
    }
}

// ---------------------------------------------------------------------------------------

/// Use 12: does the return answer the brief. No, or no answer, is unverified.
async fn verify(shared: &Arc<Shared>, goal: &str, summary: &str) -> bool {
    let Some(gate) = shared.get::<crate::gate::GateBridge>() else { return false };
    let asker = gate.asker().clone();
    let (goal, summary) = (goal.to_string(), summary.to_string());
    tokio::task::spawn_blocking(move || {
        let rendered = templates::render(
            TemplateId::ReturnValid,
            &Vars::new(asker.counter())
                .set("brief", goal.as_str())
                .set("return", summary.as_str()),
        );
        let answers = asker.ask(Use::ReturnValid, &rendered.card, &rendered.questions);
        matches!(answers.first().map(|a| &a.decoded), Some(Decoded::Noul(true)))
    })
    .await
    .unwrap_or(false)
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The parent session's output style; efficient when it cannot be read.
fn parent_style(shared: &Arc<Shared>, parent: &SessionId) -> OutputStyle {
    let id = parent.0.clone();
    shared
        .db
        .read(|c| rows::session(c, &id))
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_value(Value::String(s.output_style)).ok())
        .unwrap_or(OutputStyle::Efficient)
}

/// A failed result, ready to await, for a spawn that never started.
fn refused(agent: AgentId, summary: &str) -> Pending {
    let (tx, rx) = oneshot::channel();
    let _ = tx.send(SubagentResult {
        session: SessionId(String::new()),
        agent: agent.clone(),
        ok: false,
        ret: None,
        summary: summary.into(),
        verified: None,
    });
    Pending { agent, rx }
}

/// The spawn role, resolved entry and table for a request: the named agent, else the built-in of its role.
/// The agent's tools: the providers' set cut to the entry's `tools`, plus a shell held to its
/// `exec` patterns when it lists any (a reviewer's check shell is already in the set).
fn tools_of(shared: &Arc<Shared>, info: &AgentInfo, entry: &EffectiveAgent, access: Option<&Access>) -> Vec<Arc<dyn crate::tool::Tool>> {
    let (tools, _) = shared.tools_for(info);
    let Some(access) = access else { return tools };
    let mut tools = crate::tools::narrow(tools, access);
    if !access.exec.is_empty() && entry.base != Base::Reviewer && !tools.iter().any(|t| t.def().name == "shell") {
        tools.extend(shared.get::<crate::tools::BuiltinTools>().map(|b| b.exec_shell()));
    }
    tools
}

fn entry_for(shared: &Arc<Shared>, req: &SpawnRequest) -> Result<(SubRole, Arc<EffectiveAgent>, Option<AgentDef>), String> {
    let name = req.agent.as_deref().unwrap_or(req.role.label());
    let entry = agents::resolve(name, &shared.settings).map_err(|e| match e {
        AgentError::Unknown(n) => format!("unknown agent `{n}`; next: list agents with /agents"),
        other => other.to_string(),
    })?;
    let base = entry.base.name();
    let kind = entry.base.sub_role().ok_or_else(|| {
        format!("agent `{name}` has base {base} and cannot be spawned; next: pick an agent whose base is explore, worker, implementor, reviewer or utility")
    })?;
    if kind != req.role {
        return Err(format!(
            "agent `{name}` is a {}, the request says {}; next: set role to {} or drop the role",
            kind.label(),
            req.role.label(),
            kind.label()
        ));
    }
    let def = agents::def_of(name, &shared.settings).ok().flatten();
    Ok((kind, Arc::new(entry), def))
}

/// The teff home of the session.
fn home_of(shared: &Shared) -> Option<std::path::PathBuf> {
    crate::workflow::reload::session_home(shared).map(|home| home.root().to_path_buf())
}

/// The path with `.` and `..` folded away, without touching the disk.
fn folded(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Whether `path` (folded, and resolved through links when it exists) lies inside `base`.
fn inside(path: &std::path::Path, base: &std::path::Path) -> bool {
    if !path.starts_with(folded(base)) {
        return false;
    }
    match (std::fs::canonicalize(path), std::fs::canonicalize(base)) {
        (Ok(p), Ok(b)) => p.starts_with(b),
        _ => true,
    }
}

/// A `prompt` path: under the project, else under the teff home; one that leaves both (an
/// absolute path outside them, or `..` out of them) is an error.
fn prompt_path(shared: &Shared, path: &str) -> Result<std::path::PathBuf, String> {
    let given = std::path::Path::new(path);
    let home = home_of(shared);
    let ok = |p: &std::path::PathBuf| inside(p, &shared.root) || home.as_ref().is_some_and(|h| inside(p, h));
    if given.is_absolute() {
        let abs = folded(given);
        return if ok(&abs) { Ok(abs) } else { Err(format!("{path} is outside the project and the teff home")) };
    }
    let project = folded(&shared.root.join(given));
    let global = home.as_ref().map(|h| folded(&h.join(given)));
    let pick = match global {
        Some(g) if !project.is_file() && g.is_file() => g,
        _ => project,
    };
    if ok(&pick) { Ok(pick) } else { Err(format!("{path} is outside the project and the teff home")) }
}

/// `agents/<name>.md` of a new agent, project before global; none when neither is a readable file.
fn named_prompt(shared: &Shared, name: &str) -> Option<String> {
    let file = format!("{name}.md");
    let project = shared.root.join(".teff").join("agents").join(&file);
    let global = home_of(shared).map(|h| h.join("agents").join(&file));
    [Some(project), global].into_iter().flatten().find(|p| p.is_file()).and_then(|p| RoleDefs::read_prompt(&p).ok())
}

/// Takes the every-skill index out of block 3: an agent with a list gets its own in block 4.
fn drop_full_index(prefix: &mut Prefix, full: &str) {
    if full.is_empty() || !prefix.session.split("\n\n").any(|s| s == full) {
        return;
    }
    prefix.session = prefix.session.split("\n\n").filter(|s| *s != full).collect::<Vec<_>>().join("\n\n");
    let tokens = crate::tokens::count(full) as u64;
    if let Some(at) = prefix.pieces.iter().position(|p| p.category == ContextCategory::Instructions && p.tokens == tokens) {
        prefix.pieces.remove(at);
    }
}

/// Block 4 after the instructions: the entry's prompt (inline, `prompt` file, else role file), its skill index, then its skill bodies.
fn role_blocks(shared: &Arc<Shared>, kind: SubRole, entry: &EffectiveAgent, def: Option<&AgentDef>) -> Result<String, String> {
    let role = kind.role();
    let slot = shared.get::<RolePromptsSlot>();
    let from_file = match entry.prompt.as_deref() {
        _ if entry.prompt_text.is_some() => None,
        Some(path) => Some(
            prompt_path(shared, path)
                .and_then(|p| RoleDefs::read_prompt(&p))
                .map_err(|e| format!("agents.{}.prompt: {e}", entry.name))?,
        ),
        None if Base::parse(&entry.name).is_none() => named_prompt(shared, &entry.name),
        None => None,
    };
    let prompt = entry
        .prompt_text
        .clone()
        .or(from_file)
        .or_else(|| slot.as_ref().and_then(|s| s.0.prompt(role)))
        .unwrap_or_else(|| builtin_prompt(role, kind == SubRole::Explore).to_string());
    let mut out = vec![prompt];
    if def.is_some_and(|d| d.skills.is_some())
        && let Some(set) = shared.get::<SkillSet>()
    {
        out.extend(Some(set.get().index_of(&entry.skills)).filter(|t| !t.is_empty()));
    }
    if let Some(slot) = &slot {
        let bodies = if def.is_some_and(|d| d.skills.is_some()) { slot.0.skill_bodies(&entry.skills) } else { slot.0.preload(role) };
        for (name, body) in bodies {
            out.push(format!("# skill {name}\n{body}"));
        }
    }
    Ok(out.join("\n\n"))
}

/// The inbox section: one line per result, at most 2,000 tokens; older results shrink to
/// their summary first, then drop.
pub(crate) fn inbox_text(results: &[SubagentResult]) -> String {
    const LIMIT: usize = 2000;
    let line = |r: &SubagentResult, full: bool| {
        let flag = if r.verified == Some(false) { " (unverified)" } else { "" };
        let body = match (&r.ret, full) {
            (Some(v), true) => v.to_string(),
            _ => r.summary.clone(),
        };
        format!("{} {} {}{flag}: {body}", r.agent.0, label_of(&r.agent), if r.ok { "ok" } else { "failed" })
    };
    let mut lines: Vec<(String, bool)> = results.iter().map(|r| (line(r, true), true)).collect();
    let total = |lines: &[(String, bool)]| lines.iter().map(|(l, _)| crate::tokens::count(l)).sum::<usize>();
    for (i, r) in results.iter().enumerate() {
        if total(&lines) <= LIMIT {
            break;
        }
        lines[i] = (line(r, false), false);
    }
    while total(&lines) > LIMIT && lines.len() > 1 {
        lines.remove(0);
    }
    lines.into_iter().map(|(l, _)| l).collect::<Vec<_>>().join("\n")
}

/// HEAD of the project's repository, or empty when there is none.
fn base_commit(root: &std::path::Path) -> String {
    if !root.join(".git").exists() {
        return String::new();
    }
    let out = std::process::Command::new("git").args(["rev-parse", "--verify", "HEAD"]).current_dir(root).stderr(std::process::Stdio::null()).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

/// Lowercase hex SHA-256 of the four inputs, each length-prefixed.
fn inputs_hash(brief: &str, model: &str, config: &str, base: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for part in [brief, model, config, base] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Kills what the agent started; the walk can wait on the OS, so it stays off the async threads.
async fn sweep(session: &SessionId, agent: &AgentId) {
    let (session, agent) = (session.0.clone(), agent.0.clone());
    let _ = tokio::task::spawn_blocking(move || crate::exec::owners().sweep_agent(&session, &agent)).await;
}

/// A cited `file`, `file:line`, `file:line:column` or `file:from-to` as the file and the first line.
fn split_location(text: &str) -> (&str, Option<usize>) {
    let Some((file, tail)) = text.rsplit_once(':') else { return (text, None) };
    let Ok(last) = tail.split('-').next().unwrap_or_default().parse::<usize>() else { return (text, None) };
    if let Some((outer, middle)) = file.rsplit_once(':')
        && let Ok(line) = middle.parse::<usize>()
    {
        return (outer, Some(line));
    }
    (file, Some(last))
}

/// Where a helper agent's cited places are looked up: the worktree bound to its session, then the project root.
fn place_roots(project: &std::path::Path, session: &SessionId, write_set: &[String]) -> Vec<PathBuf> {
    let bound = crate::tool::read_root_for(session).or_else(|| crate::tool::unit_root_for(session, write_set));
    bound.into_iter().chain(std::iter::once(project.to_path_buf())).collect()
}

/// Whether the place a report names exists under one of `roots`.
fn place_exists(roots: &[PathBuf], text: &str) -> bool {
    let (file, line) = split_location(text);
    roots.iter().any(|root| crate::kernel::cites::check(root, file, line) == crate::kernel::cites::Cite::Ok)
}

fn has_files_changed(ret: &Value) -> bool {
    ret.get("files_changed").and_then(Value::as_array).is_some_and(|items| !items.is_empty())
}

/// The files the facts of the helper agent's session name as changed.
fn changed_paths(agent: &Agent) -> Vec<String> {
    let facts = agent.shared().facts.for_session(agent.session()).unwrap_or_default();
    facts.into_iter().filter(|f| crate::kernel::loop_guard::changed_fact(&f.fact)).flat_map(|f| f.fact.paths).collect()
}

/// Whether one of the `changed` paths is the file of the place `text`, whole or at the end of a longer path.
fn was_changed(changed: &[String], text: &str) -> bool {
    let file = split_location(text).0.replace('\\', "/");
    let file = file.trim_start_matches("./");
    !file.is_empty() && changed.iter().any(|p| {
        let p = p.replace('\\', "/");
        p == file || p.ends_with(&format!("/{file}"))
    })
}

/// Puts ` (not found)` after each cited place of `ret` that does not exist; returns how many and of how many.
/// A changed file that is gone was deleted by the agent, and a fact of its session says so.
fn mark_unfound(roots: &[PathBuf], changed: &[String], ret: &mut Value) -> (usize, usize) {
    let (mut missing, mut total) = (0, 0);
    let mut mark = |text: &mut Value, deletable: bool| {
        let Some(place) = text.as_str() else { return };
        total += 1;
        if !place_exists(roots, place) && !(deletable && was_changed(changed, place)) {
            missing += 1;
            *text = Value::String(format!("{place} (not found)"));
        }
    };
    if let Some(items) = ret.get_mut("files").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(|text| mark(text, false));
    }
    if let Some(items) = ret.get_mut("files_changed").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(|text| mark(text, true));
    }
    for key in ["snippets", "issues"] {
        if let Some(items) = ret.get_mut(key).and_then(Value::as_array_mut) {
            items.iter_mut().filter_map(|item| item.get_mut("location")).for_each(|text| mark(text, false));
        }
    }
    (missing, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(n: usize, ok: bool, verified: Option<bool>) -> SubagentResult {
        SubagentResult {
            agent: AgentId(format!("worker-{n}")),
            ok,
            ret: Some(serde_json::json!({"files_changed": [], "check_output": "lorem ipsum dolor ".repeat(60), "summary": format!("s{n}")})),
            summary: format!("s{n}"),
            verified,
            session: SessionId(String::new()),
        }
    }

    #[test]
    fn results_held_by_a_dropped_run_many_go_to_the_inbox() {
        let manager = Manager::new(1);
        drop(ParkOnDrop { manager: &manager, done: vec![result(1, true, Some(true)), result(2, true, None)], rest: Vec::new() });
        let parked: Vec<String> = manager.take_unclaimed().iter().map(|r| r.agent.0.clone()).collect();
        assert_eq!(parked, ["worker-1", "worker-2"]);
        assert!(manager.take_unclaimed().is_empty());
    }

    #[test]
    fn a_location_is_the_file_and_the_first_line() {
        assert_eq!(split_location("src/lib.rs"), ("src/lib.rs", None));
        assert_eq!(split_location("src/lib.rs:42"), ("src/lib.rs", Some(42)));
        assert_eq!(split_location("src/lib.rs:42:7"), ("src/lib.rs", Some(42)));
        assert_eq!(split_location("src/lib.rs:42-50"), ("src/lib.rs", Some(42)));
        assert_eq!(split_location("C:/x.rs:3"), ("C:/x.rs", Some(3)));
        assert_eq!(split_location("C:/x.rs:3:9"), ("C:/x.rs", Some(3)));
        assert_eq!(split_location("C:/x.rs"), ("C:/x.rs", None));
    }

    #[test]
    fn places_are_found_in_the_worktree_and_a_deleted_file_is_not_marked() {
        let (project, tree) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::create_dir_all(tree.path().join("src")).unwrap();
        std::fs::write(tree.path().join("src/a.rs"), "one\ntwo\n").unwrap();
        std::fs::write(project.path().join("kept.rs"), "x\n").unwrap();
        let roots = vec![tree.path().to_path_buf(), project.path().to_path_buf()];
        let mut ret = serde_json::json!({
            "files_changed": ["src/a.rs", "old.rs", "never.rs"],
            "snippets": [{"location": "src/a.rs:2:5"}, {"location": "kept.rs:1"}, {"location": "old.rs:1"}],
        });
        let changed = vec![tree.path().join("old.rs").display().to_string()];
        let (missing, total) = mark_unfound(&roots, &changed, &mut ret);
        assert_eq!((missing, total), (2, 6), "{ret}");
        assert_eq!(ret["files_changed"], serde_json::json!(["src/a.rs", "old.rs", "never.rs (not found)"]));
        assert_eq!(ret["snippets"][2]["location"], "old.rs:1 (not found)", "a snippet of a deleted file is still missing");
        assert_eq!(ret["snippets"][0]["location"], "src/a.rs:2:5");
    }

    #[test]
    fn places_are_looked_up_in_the_worktree_bound_to_the_session() {
        let session = SessionId(new_id());
        let tree = tempfile::tempdir().unwrap();
        let project = std::path::Path::new("project");
        assert_eq!(place_roots(project, &session, &[]), vec![PathBuf::from("project")]);
        let _bound = crate::tool::bind_read_root(&session, tree.path().to_path_buf());
        assert_eq!(place_roots(project, &session, &[]), vec![tree.path().to_path_buf(), PathBuf::from("project")]);
    }

    #[test]
    fn the_inbox_section_is_one_line_per_result_and_stays_within_2000_tokens() {
        let few = inbox_text(&[result(1, true, Some(true)), result(2, false, Some(false))]);
        let lines: Vec<&str> = few.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("worker-1 worker ok: {") && lines[0].contains("\"summary\":\"s1\""), "{few}");
        assert!(lines[1].starts_with("worker-2 worker failed (unverified): {"), "{few}");

        let many: Vec<_> = (1..=20).map(|n| result(n, true, Some(true))).collect();
        let text = inbox_text(&many);
        assert!(crate::tokens::count(&text) <= 2000, "{} tokens", crate::tokens::count(&text));
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.last().unwrap().contains("\"check_output\""), "the newest keeps its return");
        assert!(lines.iter().any(|l| l.ends_with(": s1") || l.ends_with(": s2") || l.ends_with(": s3")) || !lines[0].contains("worker-1 "),
            "older results shrink to their summary or drop");
        assert!(lines.iter().filter(|l| l.contains("\"check_output\"")).count() < 20);
    }
}
