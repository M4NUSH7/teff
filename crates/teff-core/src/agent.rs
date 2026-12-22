//! The step loop: model call, tool calls, results, repeat until a response has no tool call.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt;
use futures_util::future::join_all;
use serde_json::{Value, json};
use teff_provider::fallback::ModelKey;
use teff_provider::{
    Message, ModelEntry, Part, ProviderError, Role as MsgRole, StopReason, StreamEvent, ToolChoice, Usage,
};
use teff_store::{new_id, now_ms, rows};

use crate::agents::{self, Access, EffectiveAgent};
use crate::context::status::{self, StatusFacts};
use crate::context::{
    Context, DynamicSection, Prefix, RequestParams, SessionInfo, TurnInfo, date_utc, rfc3339,
};
use crate::engine::{EngineError, Shared, TurnIo, tool_specs, wait_cancel};
use crate::facts::{Fact, FactKind, codec};
use crate::hooks::{HookDecision, HookEvent};
use crate::kernel::boundary::{self, BoundaryCx, BoundaryOutcome};
use crate::kernel::loop_guard::LoopStep;
use crate::kernel::recover::{Recover, RecoverCx, Recovery};
use crate::kernel::types::{KernelState, PauseReason};
use crate::kernel::{keepalive, window};
use crate::lifecycle::budget::BudgetGuard;
use crate::models::PickError;
use crate::permission::{Approval, PermissionRequest, Verdict};
use crate::protocol::{
    ActivityPhase, ApprovalDecision, CallId, Event, Role, SessionId, TextKind, ToolStatus,
};
use crate::session::Approvals;
use crate::tool::{ActionError, AgentInfo, Method, Tool, ToolCx, ToolOutput, WriteSet};
use crate::trouble;

/// Model calls allowed in one `run`; the next one is an error.
pub const MAX_MODEL_CALLS: u32 = 60;
/// Consecutive error results of one tool allowed before the turn stops.
pub const MAX_REPEAT_FAILURES: u32 = 8;
/// Share of free text between tool calls above which the next turn gets a reminder.
pub const NARRATION_LIMIT: f64 = 0.25;
/// How long a tool may ignore an interrupt before its call is abandoned.
pub const CANCEL_GRACE: Duration = Duration::from_secs(2);

const REMINDER: &str = "Reminder: last turn had too much text between tool calls. Skip preambles and \
    restating output; report only findings, errors and caveats.";

pub struct AgentSpec {
    pub role: Role,
    pub info: AgentInfo,
    pub session: SessionId,
    pub agent: Option<crate::protocol::AgentId>,
    pub write_set: Option<Arc<WriteSet>>,
}

#[derive(Clone, Debug)]
pub struct AgentOutcome {
    /// The final response text.
    pub text: String,
    pub stop: StopReason,
    pub model_calls: u32,
    pub tool_calls: u32,
    pub usage: Usage,
    pub cancelled: bool,
}

/// Counters of one turn, written as the `turn` fact.
#[derive(Clone, Debug, Default)]
pub struct TurnStats {
    pub model_calls: u32,
    pub tool_calls: u32,
    pub narration_chars: u64,
    pub stripped_chars: u64,
    pub continued: u32,
    pub finding_chars: u64,
    pub duplicate_reads: u32,
    pub failed_edits: u32,
    /// Files the turn's edits changed, and the lines they added and removed.
    pub diff_paths: BTreeSet<String>,
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// The automatic answer in the same turn for a refused action.
const DENIED_AGAIN: &str = "you said no to this in this turn. Do not ask again; do something else or stop and say what is blocked.";
/// The automatic answer after three user refusals of one action in the session.
const DENIED_THRICE: &str = "you refused this 3 times. /permissions shows how to allow it.";

/// One action the user refused: tool, target and the command the permission check compares, or the hash of an edit's input.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DenialKey {
    tool: String,
    target: String,
    command: String,
    input: Option<String>,
}

// [SOT:perm:denied-repeat] A refused action is not asked again in the same turn, and stops asking after three refusals.
#[derive(Default)]
struct DenialMemory {
    turn: Option<u32>,
    counts: BTreeMap<DenialKey, u32>,
    denied_now: BTreeSet<DenialKey>,
    repeats: u32,
    stop: Option<String>,
}

impl DenialMemory {
    fn sync(&mut self, turn: u32) {
        if self.turn != Some(turn) {
            self.turn = Some(turn);
            self.denied_now.clear();
            self.repeats = 0;
            self.stop = None;
        }
    }

    fn answer(&mut self, turn: u32, key: &DenialKey) -> Option<String> {
        self.sync(turn);
        if self.counts.get(key).copied().unwrap_or(0) >= 3 {
            return Some(DENIED_THRICE.to_string());
        }
        if self.denied_now.contains(key) {
            self.repeats += 1;
            if self.repeats >= 2 && self.stop.is_none() {
                let command = if key.command.is_empty() { key.target.as_str() } else { key.command.as_str() };
                self.stop = Some(trouble::build(
                    "teff stopped asking",
                    &format!("The model asked for {command} again after you said no."),
                    "tell teff what to do in its place",
                ));
            }
            return Some(DENIED_AGAIN.to_string());
        }
        None
    }

    fn refused(&mut self, turn: u32, key: DenialKey) {
        self.sync(turn);
        *self.counts.entry(key.clone()).or_insert(0) += 1;
        self.denied_now.insert(key);
    }

    fn allowed(&mut self, turn: u32, key: &DenialKey) {
        self.sync(turn);
        self.counts.remove(key);
        self.denied_now.remove(key);
    }

    fn take_stop(&mut self) -> Option<String> {
        self.stop.take()
    }
}

/// Lines added and removed between two texts, past their shared first and last lines.
fn changed_lines(old: &str, new: &str) -> (u64, u64) {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    ((new.len() - head - tail) as u64, (old.len() - head - tail) as u64)
}

#[derive(Clone, Debug)]
pub struct LastCall {
    pub model: ModelKey,
    pub window: u64,
    pub usage: Usage,
}

/// Texts queued for an agent's next model call; cloned to whoever talks to the agent.
#[derive(Clone, Default)]
pub struct InboxSender(Arc<Mutex<Vec<String>>>);

impl InboxSender {
    pub fn send(&self, text: String) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).push(text);
    }

    /// Everything queued, oldest first; the queue is emptied.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

pub struct Agent {
    spec: AgentSpec,
    shared: Arc<Shared>,
    context: Context,
    tools: Vec<Arc<dyn Tool>>,
    /// The turn the message sequence counter belongs to, and the next sequence number.
    seq_turn: u32,
    next_seq: u32,
    /// Turn-part sections rendered for this turn.
    rendered_turn: Option<u32>,
    turn_sections: Vec<(DynamicSection, String)>,
    refresh_parts: bool,
    hook_ctx: Vec<String>,
    reminder_now: bool,
    remind_next: bool,
    context_used: f32,
    last_call: Option<LastCall>,
    stats: TurnStats,
    failed_tool: String,
    repeat_failures: u32,
    failure_turn: u32,
    cache_misses: crate::cache::MissTracker,
    inbox: InboxSender,
    /// Independent review: a model other than this one answers when the role has another.
    avoid: Option<ModelKey>,
    /// The agent entry's access and caps; the defaults keep v0.1.
    access: Option<Arc<Access>>,
    limits: Limits,
    /// A malformed `agents.<role>` entry of this agent: it does not run until the entry is fixed.
    config_error: Option<String>,
    /// Set only while `workflow.kernel.enabled` is true.
    loop_guard: Option<crate::kernel::loop_guard::LoopGuard>,
    /// Held while the user is asked, so calls that run together never show two prompts.
    approval_lock: tokio::sync::Mutex<()>,
    /// Set by a loop step; the next request carries it in the `Reminder` section, once.
    loop_reminder: Option<String>,
    /// The overflow count of the current context-too-long episode.
    recover: Recover,
    /// A soft compaction is scheduled for the next boundary.
    boundary_scheduled: bool,
    /// The files listed for this user turn; set only while `index.candidates` is above 0.
    candidates: Option<crate::index::candidates::CandidateSet>,
    /// Refused actions of this session and the repeats of this turn.
    denials: Mutex<DenialMemory>,
}

/// What one agent entry caps: model calls per run, and the spend over the agent's life.
#[derive(Clone, Debug)]
struct Limits {
    max_turns: u32,
    budget_usd: Option<f64>,
    budget_tokens: Option<u64>,
    spent_usd: f64,
    spent_tokens: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_turns: MAX_MODEL_CALLS, budget_usd: None, budget_tokens: None, spent_usd: 0.0, spent_tokens: 0 }
    }
}

impl Limits {
    fn of(entry: &EffectiveAgent) -> Self {
        Limits { max_turns: entry.max_turns, budget_usd: entry.budget_usd, budget_tokens: entry.budget_tokens, ..Limits::default() }
    }

    /// Budgets cap one run: the spend starts again with each run and follow-up.
    fn reset(&mut self) {
        self.spent_usd = 0.0;
        self.spent_tokens = 0;
    }

    /// Which budget is spent, if one is.
    fn exceeded(&self) -> Option<String> {
        if let Some(cap) = self.budget_usd.filter(|c| self.spent_usd >= *c) {
            return Some(format!("budget_usd {cap} reached (spent {:.4})", self.spent_usd));
        }
        self.budget_tokens
            .filter(|c| self.spent_tokens >= *c)
            .map(|cap| format!("budget_tokens {cap} reached (used {})", self.spent_tokens))
    }
}

struct Reply {
    parts: Vec<Part>,
    text: String,
    calls: Vec<(String, String, Value)>,
    usage: Option<Usage>,
    stop: StopReason,
    served: Option<String>,
    key: ModelKey,
    entry: ModelEntry,
    latency_ms: u64,
    ttft_ms: Option<u64>,
    retries: u32,
    cancelled: bool,
}

enum Next {
    Reply(Box<Reply>),
    Cancelled,
    /// The error is reported; the turn ends.
    Failed,
    /// The kernel asks the run to stop for a person; the state is already saved as paused.
    Paused(PauseReason),
}

struct CallDone {
    part: Part,
    hook_ctx: Vec<String>,
    output: Option<ToolOutput>,
    mutating: bool,
}

impl Agent {
    /// `prefix.tools` is replaced by the specs of `tools`.
    pub fn new(spec: AgentSpec, mut prefix: Prefix, tools: Vec<Arc<dyn Tool>>, shared: Arc<Shared>) -> Self {
        // The session's own agent and a workflow task agent run under the entry of their role; a
        // manager-spawned subagent (it has an id) gets its entry from the manager.
        let mut config_error = None;
        let own = spec
            .agent
            .is_none()
            .then(|| {
                let name = crate::engine::enum_str(&spec.role);
                let resolved = agents::resolve(&name, &shared.settings).and_then(|entry| agents::def_of(&name, &shared.settings).map(|def| (entry, def)));
                match resolved {
                    Ok((entry, Some(def))) => Some((Access::enforced(&entry, Some(&def), spec.info.depth).map(Arc::new), Limits::of(&entry))),
                    Ok((_, None)) => None,
                    Err(e) => {
                        config_error = Some(e.to_string());
                        None
                    }
                }
            })
            .flatten();
        let (access, limits) = own.unwrap_or((None, Limits::default()));
        let tools = match &access {
            Some(a) => crate::tools::narrow(tools, a),
            None => tools,
        };
        prefix.tools = tool_specs(&tools);
        let mut context = Context::new(prefix);
        context.set_harness(shared.harness.clone());
        let shared_settings = shared.settings.clone();
        Agent {
            spec,
            shared,
            context,
            tools,
            seq_turn: 0,
            next_seq: 0,
            rendered_turn: None,
            turn_sections: Vec::new(),
            refresh_parts: false,
            hook_ctx: Vec::new(),
            reminder_now: false,
            remind_next: false,
            context_used: 0.0,
            last_call: None,
            stats: TurnStats::default(),
            failed_tool: String::new(),
            repeat_failures: 0,
            failure_turn: 0,
            cache_misses: crate::cache::MissTracker::new(),
            inbox: InboxSender::default(),
            avoid: None,
            access,
            limits,
            config_error,
            loop_guard: {
                let kernel = &shared_settings.workflow.kernel;
                kernel.enabled.then(|| crate::kernel::loop_guard::LoopGuard::new(kernel.loop_repeat, kernel.loop_idle_turns))
            },
            approval_lock: tokio::sync::Mutex::new(()),
            loop_reminder: None,
            recover: Recover::default(),
            boundary_scheduled: false,
            candidates: None,
            denials: Mutex::new(DenialMemory::default()),
        }
    }

    /// Runs the agent under a spawned entry: its enforced access (tools are already narrowed) and caps.
    pub(crate) fn set_entry(&mut self, entry: &EffectiveAgent, access: Option<Arc<Access>>) {
        self.access = access;
        self.limits = Limits::of(entry);
    }

    fn spend(&mut self, usage: &Usage, key: &ModelKey) {
        self.limits.spent_tokens += usage.input + usage.cache_read + usage.cache_write + usage.output;
        self.limits.spent_usd += usage.cost_usd.or_else(|| self.shared.models.price(key, usage)).unwrap_or(0.0);
    }

    pub fn inbox(&self) -> InboxSender {
        self.inbox.clone()
    }

    pub fn avoid_model(&mut self, key: ModelKey) {
        self.avoid = Some(key);
    }

    pub fn role(&self) -> Role {
        self.spec.role
    }

    pub fn session(&self) -> &SessionId {
        &self.spec.session
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
    }

    /// Fraction of the model's window used by the last call.
    pub fn context_used(&self) -> f32 {
        self.context_used
    }

    pub fn last_call(&self) -> Option<&LastCall> {
        self.last_call.as_ref()
    }

    /// The loop guard slot, for the kernel to take the guard out and put it back.
    pub fn loop_guard_mut(&mut self) -> &mut Option<crate::kernel::loop_guard::LoopGuard> {
        &mut self.loop_guard
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Whether a soft compaction waits for the next boundary.
    pub fn boundary_scheduled(&self) -> bool {
        self.boundary_scheduled
    }

    pub fn set_boundary_scheduled(&mut self, scheduled: bool) {
        self.boundary_scheduled = scheduled;
    }

    pub fn stats(&self) -> &TurnStats {
        &self.stats
    }

    /// Rebuilds blocks 1 to 4 from the current parts and the providers' tool list. One cache
    /// miss, accepted.
    pub fn rebuild_prefix(&mut self, s: &SessionInfo) {
        let (tools, _) = self.shared.tools_for(&self.spec.info);
        let prefix = self.shared.prefix_for(s, &tools);
        self.tools = tools;
        self.context.replace_prefix(prefix);
    }

    /// Appends a message to the history and the store; returns the stored message id.
    pub fn push_message(&mut self, turn: u32, mut msg: Message) -> Result<String, EngineError> {
        for part in &mut msg.parts {
            if let Part::Image(image) = part {
                image.sha256 = teff_store::blobs::put(&self.shared.db, &self.shared.folder, &image.data)?;
            }
        }
        if self.seq_turn != turn {
            self.seq_turn = turn;
            self.next_seq = 0;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let id = new_id();
        let (role, content) = match msg.role {
            MsgRole::User => ("user", join_text(&msg.parts)),
            MsgRole::Assistant => ("assistant", join_text(&msg.parts)),
            MsgRole::Tool => ("tool", join_results(&msg.parts)),
        };
        let row = rows::Message {
            id: id.clone(),
            session_id: self.spec.session.0.clone(),
            turn: i64::from(turn),
            seq: i64::from(seq),
            role: role.into(),
            content: (!content.is_empty()).then_some(content),
            blocks: Some(codec::to_blocks(&msg.parts)),
            tokens: None,
            created_at: now_ms(),
        };
        self.shared.db.submit(move |tx| rows::insert_message(tx, &row));
        self.context.push(msg);
        Ok(id)
    }

    /// [`Self::push_message`] for a message the harness wrote for the model.
    pub fn push_harness_message(&mut self, turn: u32, msg: Message) -> Result<String, EngineError> {
        let id = self.push_message(turn, msg)?;
        self.mark_harness(turn, self.next_seq - 1);
        Ok(id)
    }

    /// [`Self::run`] with a prompt the harness wrote: stored as its own, and no memory is placed for it.
    pub async fn run_harness(&mut self, prompt: String, io: &TurnIo) -> Result<AgentOutcome, EngineError> {
        self.run_from(prompt, io, true).await
    }

    fn mark_harness(&self, turn: u32, seq: u32) {
        let session = self.spec.session.0.clone();
        self.shared.db.submit(move |tx| rows::set_harness_origin(tx, &session, i64::from(turn), i64::from(seq)));
    }

    /// Replaces the history with `history` loaded from the store (resume). Nothing is written.
    pub fn restore_history(&mut self, history: Vec<Message>) {
        for m in history {
            self.context.push(m);
        }
    }

    /// One model request with no tool use, stored as the session's turn: the check that a new
    /// orchestrator answers. Returns the reply text; any failure is an error, nothing retries.
    pub async fn probe(&mut self, prompt: &str, io: &TurnIo) -> Result<String, EngineError> {
        if let Some(message) = &self.config_error {
            return Err(EngineError::Build(message.clone()));
        }
        crate::kernel::steer::probe_guard(&self.shared.db, &self.shared.settings, &self.spec.session).map_err(EngineError::Internal)?;
        let turn = io.turn();
        self.push_message(turn, Message::user(prompt.to_string()))?;
        let picked = match self.shared.models.pick(self.spec.role) {
            Ok(p) => p,
            Err(PickError::NoModel { hint, .. }) => return Err(EngineError::Build(hint)),
            Err(PickError::Exhausted { .. }) => {
                return Err(EngineError::Internal("every model is rate limited".into()));
            }
        };
        let used = self.shared.models.key_in_use(&picked.key);
        for guard in &self.shared.call_guards {
            guard.before_model_call(&self.spec.session, &picked, &self.shared.settings, io).await.map_err(EngineError::Internal)?;
        }
        let dynamic = self.dynamic();
        self.context.set_dynamic(dynamic);
        let mut req = self.context.request(&RequestParams {
            model: picked.key.model.clone(),
            max_output: crate::output::role_max_output(
                &self.shared.settings.workflow.output,
                self.spec.role,
                catalogue_max_output(picked.entry.max_output),
            ),
            effort: picked.effort,
            parallel_tools: None,
            session: Some(self.spec.session.0.clone()),
        });
        req.tool_choice = ToolChoice::None;
        let policy = self.shared.models.cache_policy(self.spec.role);
        crate::cache::shape(&mut req, &policy, &picked.entry);
        let mode = self.shared.models.cache_mode(&picked.key, &picked.entry);
        let min = policy.min_prefix_tokens.unwrap_or_else(|| teff_provider::cache::min_prefix(&picked.entry));
        self.cache_misses.before(&req, self.context.epoch(), mode, &policy, min);
        let started = Instant::now();
        let sent = picked.provider.stream(&req).await;
        self.loop_reminder = None;
        let stream = match sent {
            Ok(s) => s,
            Err(e) => {
                let _ = self.provider_failure(io, &picked.key, &picked.entry, used.as_deref(), &e, (0, started, None)).await;
                return Err(e.into());
            }
        };
        match self.consume(io, stream, started).await {
            Consumed::Done(mut reply) => {
                reply.key = picked.key;
                reply.entry = picked.entry;
                self.record_usage(io, &reply).await;
                if !reply.parts.is_empty() {
                    let msg = Message { role: MsgRole::Assistant, parts: reply.parts.clone() };
                    self.push_message(turn, msg)?;
                }
                Ok(reply.text)
            }
            Consumed::Cancelled(_) => Err(EngineError::Cancelled),
            Consumed::Error(e, arrived) => {
                let _ = self.provider_failure(io, &picked.key, &picked.entry, used.as_deref(), &e, (0, started, Some(arrived))).await;
                Err(e.into())
            }
        }
    }

    /// Continues the stored message numbering of another agent on the same session.
    pub(crate) fn continue_seq_from(&mut self, other: &Agent) {
        self.seq_turn = other.seq_turn;
        self.next_seq = other.next_seq;
    }

    pub(crate) fn reset_repeat_failures(&mut self) {
        self.failed_tool.clear();
        self.repeat_failures = 0;
    }

    pub async fn run(&mut self, prompt: String, io: &TurnIo) -> Result<AgentOutcome, EngineError> {
        self.run_from(prompt, io, false).await
    }

    async fn run_from(&mut self, prompt: String, io: &TurnIo, harness: bool) -> Result<AgentOutcome, EngineError> {
        if let Some(message) = &self.config_error {
            return Err(EngineError::Build(message.clone()));
        }
        self.limits.reset();
        let turn = io.turn();
        if self.failure_turn != turn {
            self.reset_repeat_failures();
            self.failure_turn = turn;
        }
        self.render_turn_parts(turn, &prompt, io).await;
        let users_own = self.spec.info.depth == 0 && !harness;
        let placed = if users_own {
            crate::memory::inject::for_turn(&self.shared, &self.spec.session, &prompt).await
        } else {
            None
        };
        let mut message = Message::user(prompt);
        if users_own {
            message.parts.extend(io.take_images().into_iter().map(Part::Image));
        }
        let mut image_message = if message.parts.iter().any(|p| matches!(p, Part::Image(_))) {
            Some(message)
        } else {
            if harness {
                self.push_harness_message(turn, message)?;
            } else {
                self.push_message(turn, message)?;
            }
            None
        };
        if let Some(text) = placed {
            self.push_harness_message(turn, Message::user(text))?;
        }

        let mut outcome = AgentOutcome {
            text: String::new(),
            stop: StopReason::EndTurn,
            model_calls: 0,
            tool_calls: 0,
            usage: Usage::default(),
            cancelled: false,
        };
        let mut continue_done = 0;
        let mut end_next = false;
        loop {
            let mut end_after_reply = end_next;
            if io.cancelled() {
                outcome.cancelled = true;
                break;
            }
            if outcome.model_calls >= self.limits.max_turns {
                return Err(EngineError::CapReached(self.limits.max_turns));
            }
            if let Some(why) = self.limits.exceeded() {
                let line = format!("stopped: {why}; the work so far is kept");
                io.emit(Event::Status {
                    role: self.spec.role,
                    task: None,
                    verb: "stopped:".into(),
                    target: why.clone(),
                    reason: None,
                }).await;
                let mut fact = Fact::new(FactKind::Hook);
                fact.tool = Some("turn_stop".into());
                fact.detail = Some(json!({ "reason": "budget", "detail": why }));
                self.shared.facts.record(&self.spec.session, turn, fact);
                outcome.stop = StopReason::Other("budget".into());
                outcome.text = if outcome.text.is_empty() { line } else { format!("{}
{line}", outcome.text) };
                break;
            }
            if self.shared.settings.workflow.kernel.enabled
                && let Some(reason) = crate::kernel::steer::pause_requested(&self.shared.db, &self.shared.settings, &self.spec.session)
            {
                outcome.stop = StopReason::Other(format!("paused: {}", reason.as_str()));
                break;
            }
            let queued = if image_message.is_none() { self.inbox.take() } else { Vec::new() };
            if !queued.is_empty() {
                // The reply answers new user input, so its calls run.
                end_next = false;
                end_after_reply = false;
                continue_done = 0;
                outcome.text.clear();
                let lines: Vec<String> = queued.iter().map(|t| format!("message from the user: {t}")).collect();
                self.push_message(turn, Message::user(lines.join("
")))?;
            }
            let reply = match self.call_model(io, &mut image_message).await {
                Next::Reply(r) => r,
                Next::Cancelled => {
                    outcome.cancelled = true;
                    break;
                }
                Next::Failed => {
                    outcome.stop = StopReason::Other("error".into());
                    break;
                }
                Next::Paused(reason) => {
                    outcome.stop = StopReason::Other(format!("paused: {}", reason.as_str()));
                    break;
                }
            };
            outcome.model_calls += 1;
            self.stats.model_calls += 1;
            let reply = *reply;
            let has_calls = !reply.calls.is_empty();
            let chars = reply.text.chars().count() as u64;
            if has_calls {
                self.stats.narration_chars += chars;
            } else {
                self.stats.finding_chars += chars;
            }
            if let Some(u) = &reply.usage {
                add_usage(&mut outcome.usage, u);
                self.spend(u, &reply.key);
            }
            self.record_usage(io, &reply).await;

            if has_calls {
                continue_done = 0;
                outcome.text.clear();
            }
            let (parts, stripped) = crate::output::strip_narration(
                &reply.parts,
                has_calls,
                &self.shared.settings.workflow.output,
            );
            self.stats.stripped_chars += stripped;
            let msg_id = if parts.is_empty() {
                String::new()
            } else {
                self.push_message(
                    turn,
                    Message {
                        role: MsgRole::Assistant,
                        parts,
                    },
                )?
            };
            if !has_calls {
                outcome.text.push_str(&reply.text);
                outcome.stop = reply.stop;
                outcome.cancelled = reply.cancelled || io.cancelled();
                if outcome.stop == StopReason::MaxTokens && !outcome.cancelled {
                    if crate::output::continue_allowed(
                        &self.shared.settings.workflow.output,
                        self.spec.role,
                        continue_done,
                    ) {
                        self.push_harness_message(turn, Message::user(crate::output::CONTINUE_TEXT))?;
                        continue_done += 1;
                        self.stats.continued += 1;
                        continue;
                    }
                    io.emit(Event::Status {
                        role: self.spec.role,
                        task: None,
                        verb: "cut".into(),
                        target: "reply reached the output cap".into(),
                        reason: None,
                    }).await;
                }
                if outcome.text.trim().is_empty() && !outcome.cancelled && self.spec.agent.is_none() && self.spec.info.depth == 0 {
                    let message = trouble::build(
                        "The model sent an empty answer",
                        "It ended without text and without a tool.",
                        "send the message again, or /model to use another one",
                    );
                    io.emit(Event::Error { message }).await;
                }
                break;
            }

            if end_after_reply && !reply.cancelled {
                let results = reply.calls.into_iter()
                    .map(|(id, _, _)| Part::ToolResult {
                        id,
                        content: "not run: the gate checks the plan now".into(),
                        is_error: true,
                    })
                    .collect();
                self.push_message(turn, Message { role: MsgRole::Tool, parts: results })?;
                let mut fact = Fact::new(FactKind::Hook);
                fact.tool = Some("turn_stop".into());
                fact.detail = Some(json!({ "reason": "plan_recorded" }));
                self.shared.facts.record(&self.spec.session, turn, fact);
                outcome.stop = StopReason::Other("plan_recorded".into());
                outcome.cancelled = reply.cancelled || io.cancelled();
                break;
            }

            let mut results = Vec::with_capacity(reply.calls.len());
            let mut cancelled = reply.cancelled;
            let mut plan_end = None;
            let mut halted: Option<crate::contract::Halt> = None;
            let mut batch: Vec<crate::kernel::loop_guard::BatchCall> = Vec::new();
            // [SOT:kernel:parallel-reads] Calls run range by range; a range runs together and is handled in call order.
            let kernel = &self.shared.settings.workflow.kernel;
            let cap = if kernel.enabled { kernel.parallel_reads as usize } else { 1 };
            let shareable: Vec<bool> = reply.calls.iter()
                .map(|(id, name, input)| cap > 1 && reply.calls.len() > 1 && self.may_share_range(io, id, name, input))
                .collect();
            let ranges = crate::kernel::parallel::groups(&shareable, cap);
            let mut calls = reply.calls.into_iter();
            for range in ranges {
                let members = calls.by_ref().take(range.len());
                let skip = if halted.is_some() {
                    Some("not run: stopped after unapproved deviations")
                } else if self.repeat_failures == self.failure_limit() {
                    // Pair every pending call so a subsequent turn can reuse this history.
                    Some("not run: repeated tool failures")
                } else {
                    None
                };
                if let Some(why) = skip {
                    results.extend(members.map(|(id, _, _)| Part::ToolResult { id, content: why.into(), is_error: true }));
                    continue;
                }
                if cancelled || io.cancelled() {
                    cancelled = true;
                    results.extend(members.map(|(id, _, _)| cancelled_result(&id)));
                    continue;
                }
                let mut names = Vec::with_capacity(range.len());
                let mut running = Vec::with_capacity(range.len());
                for (id, name, input) in members {
                    if self.loop_guard.is_some() {
                        batch.push(crate::kernel::loop_guard::BatchCall { id: CallId(id.clone()), tool: name.clone(), args: input.clone() });
                    }
                    names.push(name.clone());
                    running.push(self.exec_call(io, &msg_id, id, name, input));
                }
                let finished = join_all(running).await;
                halted = self.halt_verdict();
                for (name, done) in names.into_iter().zip(finished) {
                    outcome.tool_calls += 1;
                    self.stats.tool_calls += 1;
                    self.hook_ctx.extend(done.hook_ctx);
                    if let Some(out) = &done.output {
                        if matches!(&out.compression, Some(c) if c.method == Method::Pointer) {
                            self.stats.duplicate_reads += 1;
                        }
                        if name == "edit" && out.status == ToolStatus::Failed {
                            self.stats.failed_edits += 1;
                        }
                        for d in &out.diffs {
                            let (added, removed) = changed_lines(&d.old, &d.new);
                            self.stats.diff_paths.insert(d.path.clone());
                            self.stats.lines_added += added;
                            self.stats.lines_removed += removed;
                        }
                        if name == "plan" {
                            plan_end = Some(out.end_run);
                        }
                    }
                    // The counter stays at the limit once reached, whatever the rest of the range did.
                    if self.repeat_failures != self.failure_limit() {
                        if matches!(&done.part, Part::ToolResult { is_error: true, .. }) {
                            self.repeat_failures = if self.failed_tool == name {
                                self.repeat_failures + 1
                            } else {
                                1
                            };
                            self.failed_tool = name;
                        } else if name == self.failed_tool || done.mutating {
                            self.repeat_failures = 0;
                            self.failed_tool.clear();
                        }
                    }
                    results.push(done.part);
                }
            }
            // The last plan result of the batch decides; a later taskless plan reopens the run.
            if let Some(end) = plan_end {
                end_next = end;
            }
            let seen = if self.loop_guard.is_some() { results.clone() } else { Vec::new() };
            self.push_message(
                turn,
                Message {
                    role: MsgRole::Tool,
                    parts: results,
                },
            )?;
            if let Some(note) = self.denial_stop() {
                io.emit(Event::Error { message: note.clone() }).await;
                outcome.stop = StopReason::Other("denied_repeat".into());
                outcome.text = note;
                break;
            }
            match crate::kernel::loop_guard::after_batch(self, io, turn, &batch, &seen).await {
                LoopStep::Continue => {}
                LoopStep::EndTurn(line) => {
                    outcome.stop = StopReason::Other("loop".into());
                    outcome.text = if outcome.text.is_empty() { line } else { format!("{}
{line}", outcome.text) };
                    break;
                }
                LoopStep::Remind(text) => self.loop_reminder = Some(text),
            }
            if let Some(halt) = halted {
                self.apply_halt(io, turn, &halt).await;
                if self.spec.agent.is_some() {
                    outcome.cancelled = true;
                } else {
                    outcome.stop = StopReason::Other("deviation".into());
                    outcome.text = halt.summary();
                }
                break;
            }
            if cancelled {
                outcome.cancelled = true;
                break;
            }
            let limit = self.failure_limit();
            if self.repeat_failures == limit {
                let target = format!("{} failed {limit} times in a row", self.failed_tool);
                let line = format!("stopped: {target}");
                io.emit(Event::Status {
                    role: self.spec.role,
                    task: None,
                    verb: "stopped:".into(),
                    target,
                    reason: None,
                }).await;
                let mut fact = Fact::new(FactKind::Hook);
                fact.tool = Some("turn_stop".into());
                fact.detail = Some(json!({
                    "reason": "repeated_failure", "tool": self.failed_tool, "count": limit,
                }));
                self.shared.facts.record(&self.spec.session, turn, fact);
                if self.spec.agent.is_some() {
                    return Err(EngineError::Internal(line));
                }
                outcome.stop = StopReason::Other("repeated_failure".into());
                outcome.text = line;
                break;
            }
            // Only the session's own agent: others share its message log and must not rebuild from it.
            if self.shared.settings.workflow.kernel.enabled && self.spec.info.depth == 0 {
                let cx = BoundaryCx { agent: &mut *self, io, turn, at_checkpoint: false, model_changed: false };
                if let BoundaryOutcome::Pause(reason) = boundary::apply(cx).await {
                    let _ = KernelState::mark_paused(&self.shared.db, &self.spec.session.0, reason);
                    outcome.stop = StopReason::Other(format!("paused: {}", reason.as_str()));
                    break;
                }
            }
        }
        Ok(outcome)
    }

    /// Writes the `turn` fact, decides next turn's reminder and resets the counters.
    pub fn finish_turn(&mut self, turn: u32, aborted: bool) {
        self.reset_repeat_failures();
        self.failure_turn = 0;
        self.candidates = None;
        let s = std::mem::take(&mut self.stats);
        let total = s.narration_chars + s.finding_chars;
        let ratio = if total == 0 { 0.0 } else { s.narration_chars as f64 / total as f64 };
        let budget = self.shared.settings.workflow.output.narration_chars;
        self.remind_next = ratio > NARRATION_LIMIT
            || (budget > 0 && s.narration_chars > u64::from(budget));
        let mut fact = Fact::new(FactKind::Turn);
        let mut detail = json!({
            "model_calls": s.model_calls,
            "tool_calls": s.tool_calls,
            "narration_chars": s.narration_chars,
            "stripped_chars": s.stripped_chars,
            "continued": s.continued,
            "finding_chars": s.finding_chars,
            "duplicate_reads": s.duplicate_reads,
            "failed_edits": s.failed_edits,
            "aborted": aborted,
            "version": env!("CARGO_PKG_VERSION"),
        });
        if !s.diff_paths.is_empty() {
            detail["diff"] = json!({ "files": s.diff_paths.len(), "added": s.lines_added, "removed": s.lines_removed });
        }
        fact.detail = Some(detail);
        self.shared.facts.record(&self.spec.session, turn, fact);
    }

    // -----------------------------------------------------------------------------------
    // Dynamic block

    /// The next `run` in this turn renders the turn-part sections again; hook context and reminder stay.
    pub fn refresh_turn_parts(&mut self) {
        self.refresh_parts = true;
    }

    async fn render_turn_parts(&mut self, turn: u32, prompt: &str, io: &TurnIo) {
        let refresh = std::mem::take(&mut self.refresh_parts);
        if self.rendered_turn == Some(turn) {
            if !refresh {
                return;
            }
        } else {
            self.rendered_turn = Some(turn);
            self.hook_ctx = io.hook_context();
            self.reminder_now = std::mem::take(&mut self.remind_next);
            self.candidates = self.build_candidates(prompt);
        }
        let info = TurnInfo {
            write_set: self.spec.write_set.is_some(),
            session: self.spec.session.clone(),
            turn,
            role: self.spec.role,
            prompt: prompt.to_string(),
            context_used: self.context_used,
        };
        let mut sections: BTreeMap<DynamicSection, Vec<String>> = BTreeMap::new();
        for part in &self.shared.turn_parts {
            if let Some(text) = part.render(&info).await.filter(|t| !t.is_empty()) {
                sections.entry(part.section()).or_default().push(text);
            }
        }
        self.turn_sections = sections
            .into_iter()
            .map(|(s, v)| (s, v.join("\n")))
            .collect();
    }

    /// The candidate files for a user turn; `None` unless the session agent runs with `index.candidates` above 0.
    fn build_candidates(&self, prompt: &str) -> Option<crate::index::candidates::CandidateSet> {
        let max = self.shared.settings.config.index.candidates as usize;
        if max == 0 || self.spec.info.depth != 0 {
            return None;
        }
        let index = self.shared.index.as_ref()?;
        let vocab = self.shared.get::<crate::sot::SotState>().map(|s| s.snapshot()).unwrap_or_default();
        Some(crate::index::candidates::build(index, &self.shared.db, &vocab, prompt, max))
    }

    fn dynamic(&mut self) -> Vec<(DynamicSection, String)> {
        let mut sections: BTreeMap<DynamicSection, Vec<String>> = BTreeMap::new();
        for (s, t) in &self.turn_sections {
            sections.entry(*s).or_default().push(t.clone());
        }
        if !self.hook_ctx.is_empty() {
            sections
                .entry(DynamicSection::Hooks)
                .or_default()
                .splice(0..0, self.hook_ctx.iter().cloned());
        }
        if self.reminder_now {
            sections.entry(DynamicSection::Reminder).or_default().push(REMINDER.into());
        }
        if self.shared.settings.workflow.kernel.enabled
            && let Some(line) = crate::kernel::steer::steer_line(&self.shared, &self.spec.session)
        {
            sections.entry(DynamicSection::Reminder).or_default().push(line);
        }
        // Kept until a reply is consumed, so a retried request carries it too.
        if let Some(text) = &self.loop_reminder {
            sections.entry(DynamicSection::Reminder).or_default().push(text.clone());
        }
        if let Some(text) = self.candidates.as_ref().and_then(|c| c.render()) {
            sections.entry(DynamicSection::Candidates).or_default().push(text);
        }
        if self.spec.info.depth == 0 {
            sections.entry(DynamicSection::Clock).or_default().push(self.status_line());
        }
        sections.entry(DynamicSection::Clock).or_default().push(format!(
            "date {} · context {}%",
            date_utc(SystemTime::now()),
            (self.context_used * 100.0).round() as u32
        ));
        sections.into_iter().map(|(s, v)| (s, v.join("\n"))).collect()
    }

    /// The one status line: mode, size, milestone, budget and what is blocked.
    fn status_line(&self) -> String {
        let guard = BudgetGuard::new(
            self.shared.db.clone(),
            self.shared.settings.workflow.budget.session_usd,
        );
        let mut blocked = Vec::new();
        let (used, limit) = match guard.state(&self.spec.session) {
            Ok(state) => {
                if state.paused {
                    blocked.push("budget".to_string());
                }
                (Some(state.spent_usd), state.limit_usd)
            }
            Err(_) => (None, None),
        };
        let facts = StatusFacts {
            mode: self.shared.mode(),
            size: None,
            milestone: None,
            budget_used_usd: used,
            budget_limit_usd: limit,
            blocked,
        };
        status::line(&facts)
    }

    // -----------------------------------------------------------------------------------
    // Model call

    /// The names of the providers of the models of this agent's role, each once, in the order of the list.
    fn limited_providers(&self) -> Vec<String> {
        let role = match self.spec.role {
            Role::Orchestrator => crate::config::Role::Orchestrator,
            Role::Implementor => crate::config::Role::Implementor,
            Role::Worker => crate::config::Role::Worker,
            Role::Reviewer => crate::config::Role::Reviewer,
            Role::Utility => crate::config::Role::Utility,
        };
        let listed = match crate::models::AgentModels::current() {
            Some(own) => own.models,
            None => self.shared.settings.workflow.models_for(role).map(<[_]>::to_vec).unwrap_or_default(),
        };
        let mut names: Vec<String> = Vec::new();
        for model in &listed {
            let name = provider_name(&model.provider);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    async fn call_model(&mut self, io: &TurnIo, image_message: &mut Option<Message>) -> Next {
        let mut retries = 0u32;
        let mut limit_pauses = 0u32;
        let mut limit_wait = Duration::ZERO;
        let mut reset_none = false;
        let mut quota = false;
        loop {
            if io.cancelled() {
                return Next::Cancelled;
            }
            let pick = match &self.avoid {
                Some(key) => self.shared.models.pick_avoiding(self.spec.role, key),
                None => self.shared.models.pick(self.spec.role),
            };
            let picked = match pick {
                Ok(p) => p,
                Err(PickError::NoModel { hint, .. }) => {
                    self.report_error(io, "provider", Some("no_model"), &hint, Value::Null).await;
                    return Next::Failed;
                }
                // [SOT:limit:retry-cap] A limit pause retries at most 3 times or 10 minutes for one request, then stops.
                Err(PickError::Exhausted { until }) => {
                    let cap = Duration::from_secs(600);
                    if limit_pauses >= 3 || limit_wait >= cap {
                        let reason = limit_stop_reason(&self.limited_providers(), quota);
                        io.emit(Event::Error { message: reason }).await;
                        return Next::Failed;
                    }
                    let wait = if reset_none {
                        Duration::from_secs(match limit_pauses {
                            0 => 20,
                            1 => 40,
                            _ => 80,
                        })
                    } else {
                        until.duration_since(SystemTime::now()).unwrap_or(Duration::ZERO)
                    };
                    let wait = wait.min(cap.saturating_sub(limit_wait));
                    io.emit(Event::Paused {
                        reason: limit_reason(&self.limited_providers()),
                        until: Some(rfc3339(SystemTime::now() + wait)),
                    })
                    .await;
                    let mut cancel = io.cancel_rx();
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        () = wait_cancel(&mut cancel) => return Next::Cancelled,
                    }
                    limit_pauses += 1;
                    limit_wait += wait;
                    io.emit(Event::Resumed).await;
                    if limit_wait >= cap {
                        let reason = limit_stop_reason(&self.limited_providers(), quota);
                        io.emit(Event::Error { message: reason }).await;
                        return Next::Failed;
                    }
                    continue;
                }
            };
            let used = self.shared.models.key_in_use(&picked.key);
            if self.shared.settings.workflow.kernel.enabled && self.spec.info.depth == 0 {
                let model_changed =self.last_call.as_ref().is_some_and(|c| c.model != picked.key);
                let cx = BoundaryCx { agent: &mut *self, io, turn: io.turn(), at_checkpoint: false, model_changed };
                if let BoundaryOutcome::Pause(reason) = boundary::apply(cx).await {
                    let _ = KernelState::mark_paused(&self.shared.db, &self.spec.session.0, reason);
                    return Next::Paused(reason);
                }
            }
            if image_message.is_some() && !picked.entry.caps.image_input {
                self.report_error(io, "provider", Some("no_image_input"), &format!(
                    "{} does not take images; /model shows the models that do (img column)", picked.key
                ), Value::Null).await;
                return Next::Failed;
            }
            if let Some(message) = image_message.take()
                && let Err(error) = self.push_message(io.turn(), message)
            {
                self.report_error(io, "store", None, &error.to_string(), Value::Null).await;
                return Next::Failed;
            }
            for guard in &self.shared.call_guards {
                if let Err(reason) = guard.before_model_call(&self.spec.session, &picked, &self.shared.settings, io).await {
                    self.report_error(io, "guard", None, &reason, Value::Null).await;
                    return Next::Failed;
                }
                if io.cancelled() {
                    return Next::Cancelled;
                }
            }
            let dynamic = self.dynamic();
            self.context.set_dynamic(dynamic);
            let mut req = self.context.request(&RequestParams {
                model: picked.key.model.clone(),
                max_output: crate::output::role_max_output(
                    &self.shared.settings.workflow.output,
                    self.spec.role,
                    catalogue_max_output(picked.entry.max_output),
                ),
                effort: picked.effort,
                parallel_tools: picked.entry.caps.parallel_tools.then_some(true),
                session: Some(self.spec.session.0.clone()),
            });
            let policy = self.shared.models.cache_policy(self.spec.role);
            if !picked.entry.caps.image_input {
                for part in req.messages.iter_mut().flat_map(|m| &mut m.parts) {
                    if let Part::Image(image) = part {
                        *part = Part::Text(format!(
                            "[image {} omitted: model has no image input]",
                            image.sha256.chars().take(8).collect::<String>()
                        ));
                    }
                }
            }
            crate::cache::shape(&mut req, &policy, &picked.entry);
            if let Some(guard) = self.loop_guard.as_mut() {
                guard.shape_request(&mut req);
            }
            let mode = self.shared.models.cache_mode(&picked.key, &picked.entry);
            // One slot per session: only the session's own agent fills it.
            if self.shared.settings.workflow.kernel.enabled && self.spec.info.depth == 0 {
                keepalive::remember(&self.shared, &picked.provider, &req, keepalive::KeepPlan::for_cache(mode, req.cache_ttl));
            }
            let min = policy
                .min_prefix_tokens
                .unwrap_or_else(|| teff_provider::cache::min_prefix(&picked.entry));
            self.cache_misses.before(&req, self.context.epoch(), mode, &policy, min);
            self.phase(io, ActivityPhase::Thinking, None).await;
            let started = Instant::now();
            let stream = match picked.provider.stream(&req).await {
                Ok(s) => s,
                Err(e) => {
                    match self.recover_overflow(io, &picked.key, &e).await {
                        Some(Recovery::Retry) => continue,
                        Some(Recovery::Pause) => return Next::Paused(PauseReason::ContextTooLong),
                        None => {}
                    }
                    if let Some((none, is_quota)) = limit_error(&e) {
                        reset_none = none;
                        quota = is_quota;
                    }
                    match self.provider_failure(io, &picked.key, &picked.entry, used.as_deref(), &e, (retries, started, None)).await {
                        Failure::Retry => {
                            retries += 1;
                            self.phase(io, ActivityPhase::Retrying, None).await;
                            continue;
                        }
                        Failure::End => return Next::Failed,
                    }
                }
            };
            match self.consume(io, stream, started).await {
                Consumed::Done(mut reply) => {
                    for text in picked.provider.take_notices() {
                        io.emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
                    }
                    self.recover.on_success();
                    self.loop_reminder = None;
                    reply.key = picked.key;
                    reply.entry = picked.entry;
                    reply.retries = retries;
                    return Next::Reply(Box::new(reply));
                }
                Consumed::Cancelled(mut reply) => {
                    reply.key = picked.key;
                    reply.entry = picked.entry;
                    reply.retries = retries;
                    reply.cancelled = true;
                    return if reply.parts.is_empty() {
                        self.record_usage(io, &reply).await;
                        Next::Cancelled
                    } else {
                        Next::Reply(Box::new(reply))
                    };
                }
                Consumed::Error(e, arrived) => {
                    match self.recover_overflow(io, &picked.key, &e).await {
                        Some(Recovery::Retry) => continue,
                        Some(Recovery::Pause) => return Next::Paused(PauseReason::ContextTooLong),
                        None => {}
                    }
                    if let Some((none, is_quota)) = limit_error(&e) {
                        reset_none = none;
                        quota = is_quota;
                    }
                    match self.provider_failure(io, &picked.key, &picked.entry, used.as_deref(), &e, (retries, started, Some(arrived))).await {
                        Failure::Retry => {
                            retries += 1;
                            self.phase(io, ActivityPhase::Retrying, None).await;
                            continue;
                        }
                        Failure::End => return Next::Failed,
                    }
                }
            }
        }
    }

    /// The kernel's answer to a context-too-long reply; `None` (the caller reports the error) unless the kernel is on, this is the session's own agent and `e` is that error.
    async fn recover_overflow(&mut self, io: &TurnIo, key: &ModelKey, e: &ProviderError) -> Option<Recovery> {
        if !self.shared.settings.workflow.kernel.enabled || self.spec.info.depth > 0 || !matches!(e, ProviderError::ContextTooLong) {
            return None;
        }
        let sent_tokens = self.context.breakdown().rows.iter().map(|(_, n)| n).sum();
        let cx = RecoverCx {
            shared: &self.shared,
            context: &mut self.context,
            session: &self.spec.session,
            io,
            turn: io.turn(),
            key,
            sent_tokens,
        };
        Some(self.recover.on_overflow(cx).await)
    }

    /// The working indicator's phase. A subagent's work shows as the session `Orchestrating`.
    async fn phase(&self, io: &TurnIo, phase: ActivityPhase, detail: Option<String>) {
        if self.spec.agent.is_some() {
            io.activity(ActivityPhase::Orchestrating, None).await;
        } else {
            io.activity(phase, detail).await;
        }
    }

    async fn provider_failure(
        &self,
        io: &TurnIo,
        key: &ModelKey,
        entry: &ModelEntry,
        used: Option<&str>,
        e: &ProviderError,
        (retries, started, arrived): (u32, Instant, Option<bool>),
    ) -> Failure {
        if matches!(e, ProviderError::RateLimited { .. } | ProviderError::QuotaExhausted { .. }) {
            self.shared.models.report_used(key, used, e);
            for text in self.shared.models.take_notices() {
                io.emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
            }
            return Failure::Retry;
        }
        let code = match e {
            ProviderError::Auth => "auth",
            ProviderError::ContextTooLong => "context_too_long",
            ProviderError::BadRequest { .. } => "bad_request",
            ProviderError::Server { .. } => "server",
            ProviderError::Network { .. } => "network",
            ProviderError::Decode { .. } => "decode",
            ProviderError::RateLimited { .. } | ProviderError::QuotaExhausted { .. } => "limit",
        };
        let row = rows::Usage {
            id: new_id(),
            session_id: self.spec.session.0.clone(),
            turn: i64::from(io.turn()),
            provider: key.provider.clone(),
            model_requested: key.model.clone(),
            latency_ms: Some(started.elapsed().as_millis() as i64),
            created_at: now_ms(),
            agent_type: Some(crate::stats::role_name(self.spec.role).into()),
            outcome: "failed".into(),
            error_kind: Some(code.into()),
            retries: i64::from(retries),
            fallback: self.shared.models.is_fallback(self.spec.role, key),
            ..rows::Usage::default()
        };
        self.shared.db.submit(move |tx| rows::insert_usage(tx, &row));
        let tried = retries + if e.is_transient() && arrived.is_none() { teff_provider::http::RetryPolicy::default().retries + 1 } else { 1 };
        let held = matches!(e, ProviderError::ContextTooLong).then(|| {
            let sent: u64 = self.context.breakdown().rows.iter().map(|(_, n)| n).sum();
            (sent, window::effective_for(&self.shared, key, entry))
        });
        let tail = self.shared.models.key_tail(key);
        let message = provider_words(&provider_name(&key.provider), e, tried, arrived, held, tail.as_deref());
        self.report_error(io, "provider", Some(code), &message, json!({"model": key.to_string()})).await;
        Failure::End
    }

    /// An `errors` row and an `Event::Error`.
    async fn report_error(&self, io: &TurnIo, kind: &str, code: Option<&str>, message: &str, context: Value) {
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: Some(self.spec.session.0.clone()),
            kind: kind.into(),
            code: code.map(str::to_owned),
            message: message.into(),
            context: (!context.is_null()).then(|| context.to_string()),
            created_at: now_ms(),
        };
        self.shared.db.submit(move |tx| rows::insert_error(tx, &row));
        io.emit(Event::Error {
            message: message.into(),
        })
        .await;
    }

    async fn consume(&self, io: &TurnIo, mut stream: teff_provider::EventStream, started: Instant) -> Consumed {
        let mut asm = Assembly::default();
        let mut cancel = io.cancel_rx();
        let mut ttft = None;
        let outcome = loop {
            let item = tokio::select! {
                biased;
                () = wait_cancel(&mut cancel) => break Ending::Cancelled,
                item = stream.next() => item,
            };
            let ev = match item {
                None => {
                    break Ending::Error(ProviderError::Network {
                        detail: "stream ended before it finished".into(),
                    });
                }
                Some(Err(e)) => break Ending::Error(e),
                Some(Ok(ev)) => ev,
            };
            if ttft.is_none() {
                ttft = Some(started.elapsed().as_millis() as u64);
            }
            match ev {
                StreamEvent::TextDelta(t) => {
                    self.phase(io, ActivityPhase::Writing, None).await;
                    asm.switch_to(io, TextKind::Finding).await;
                    asm.text.push_str(&t);
                    io.emit(Event::Text {
                        kind: TextKind::Finding,
                        text: t,
                        done: false,
                    })
                    .await;
                }
                StreamEvent::ThinkingDelta(t) => {
                    self.phase(io, ActivityPhase::Thinking, None).await;
                    asm.switch_to(io, TextKind::Reasoning).await;
                    asm.thinking_text.push_str(&t);
                    io.emit(Event::Text {
                        kind: TextKind::Reasoning,
                        text: t,
                        done: false,
                    })
                    .await;
                }
                StreamEvent::Thinking(part) => asm.thinking.push(part),
                StreamEvent::ToolCallStart { index, id, name } => {
                    asm.calls.insert(index, (id, name, String::new(), false));
                }
                StreamEvent::ToolCallArgs { index, fragment } => {
                    asm.calls.entry(index).or_default().2.push_str(&fragment);
                }
                StreamEvent::ToolCallEnd { index } => {
                    asm.calls.entry(index).or_default().3 = true;
                }
                StreamEvent::Usage(u) => asm.usage = Some(u),
                StreamEvent::Done { stop, model_served } => {
                    asm.stop = Some(stop);
                    asm.served = model_served;
                    break Ending::Done;
                }
            }
        };
        asm.close(io).await;
        let latency_ms = started.elapsed().as_millis() as u64;
        match outcome {
            Ending::Error(e) => Consumed::Error(e, !asm.text.is_empty() || !asm.calls.is_empty()),
            Ending::Done => Consumed::Done(asm.into_reply(false, latency_ms, ttft)),
            Ending::Cancelled => Consumed::Cancelled(asm.into_reply(true, latency_ms, ttft)),
        }
    }

    async fn record_usage(&mut self, io: &TurnIo, reply: &Reply) {
        let turn = io.turn();
        let usage = reply.usage.clone().unwrap_or_default();
        let window = crate::kernel::window::effective_for(&self.shared, &reply.key, &reply.entry);
        self.last_call = Some(LastCall {
            model: reply.key.clone(),
            window,
            usage: usage.clone(),
        });
        let input_side = usage.input + usage.cache_read + usage.cache_write;
        if reply.usage.is_some() && !reply.cancelled {
            window::learn_success_for(&self.shared, &reply.key, &reply.entry, input_side);
        }
        let cache_miss = reply
            .usage
            .as_ref()
            .and_then(|u| self.cache_misses.after(u, &reply.key, SystemTime::now()))
            .map(|m| m.as_str());
        let role = crate::stats::role_name(self.spec.role);
        let fallback = self.shared.models.is_fallback(self.spec.role, &reply.key);
        let uncached = |u: &Usage| {
            let folded = Usage {
                input: u.input + u.cache_read + u.cache_write,
                cache_read: 0,
                cache_write: 0,
                cost_usd: None,
                ..u.clone()
            };
            self.shared.models.price(&reply.key, &folded)
        };
        let mut row = rows::Usage {
            id: new_id(),
            session_id: self.spec.session.0.clone(),
            turn: i64::from(turn),
            provider: reply.key.provider.clone(),
            model_requested: reply.key.model.clone(),
            model_served: reply.served.clone(),
            latency_ms: Some(reply.latency_ms as i64),
            created_at: now_ms(),
            cache_miss: cache_miss.map(str::to_owned),
            agent_type: Some(role.into()),
            outcome: if reply.cancelled { "cancelled" } else { "ok" }.into(),
            retries: i64::from(reply.retries),
            ttft_ms: reply.ttft_ms.map(|t| t as i64),
            fallback,
            ..rows::Usage::default()
        };
        if let Some(u) = &reply.usage {
            let cost = u
                .cost_usd
                .or_else(|| self.shared.models.price(&reply.key, u))
                .unwrap_or(0.0);
            self.context_used = if window > 0 { (input_side as f64 / window as f64) as f32 } else { 0.0 };
            io.emit(Event::Usage {
                input: u.input,
                output: u.output,
                cache_read: u.cache_read,
                cache_write: u.cache_write,
                reasoning: u.reasoning,
                cost_usd: cost,
                context_used: if window > 0 { self.context_used } else { -1.0 },
                model: reply.key.model.clone(),
            })
            .await;
            row.input = u.input as i64;
            row.output = u.output as i64;
            row.cache_read = u.cache_read as i64;
            row.cache_write = u.cache_write as i64;
            row.reasoning = u.reasoning as i64;
            row.response_id = u.response_id.clone();
            row.cache_write_known = u.cache_write_known;
            row.cost_usd = u.cost_usd.or_else(|| self.shared.models.price(&reply.key, u));
            row.cost_uncached_usd = uncached(u);
        }
        self.shared.db.submit(move |tx| rows::insert_usage(tx, &row));
        let mut fact = Fact::new(FactKind::Model);
        fact.tokens_in = Some(input_side);
        fact.tokens_out = Some(usage.output);
        fact.detail = Some(json!({
            "model_served": reply.served,
            "latency_ms": reply.latency_ms,
            "ttft_ms": reply.ttft_ms,
            "retries": reply.retries,
            "cache_miss": cache_miss,
        }));
        self.shared.facts.record(&self.spec.session, turn, fact);
    }

    // -----------------------------------------------------------------------------------
    // The call site

    fn tool_cx(&self, io: &TurnIo, call: &CallId) -> ToolCx {
        ToolCx {
            session: self.spec.session.clone(),
            turn: io.turn(),
            call: call.clone(),
            role: self.spec.role,
            agent: self.spec.agent.clone(),
            root: self.shared.root.clone(),
            folder: self.shared.folder.clone(),
            db: self.shared.db.clone(),
            settings: self.shared.settings.clone(),
            index: self.shared.index.clone(),
            write_set: self.spec.write_set.clone(),
            cancel: io.cancel_rx(),
            harness: self.shared.harness.clone(),
            access: self.access.clone(),
            jobs: self.shared.get::<crate::jobs::Jobs>(),
        }
        .rooted()
    }

    /// With `main_contract`, the depth-0 agent runs under the contract of the first plan task that has a write set.
    fn bind_main_contract(&self, turn: u32, cx: &mut ToolCx) -> Option<crate::protocol::AgentId> {
        #[derive(serde::Deserialize)]
        struct Task {
            id: String,
            #[serde(default)]
            title: String,
            #[serde(default)]
            write_set: Vec<String>,
            #[serde(default)]
            verification: Vec<String>,
            #[serde(default)]
            commands: Vec<String>,
        }
        let settings = &self.shared.settings;
        // Only the session's own agent: a workflow task agent (depth 1, no id) is not the main agent.
        if self.spec.agent.is_some() || self.spec.info.depth != 0 || !settings.config.plan.enforce {
            return None;
        }
        let policy = crate::contract::main_policy(settings);
        if !policy.main_contract {
            return None;
        }
        let book = self.shared.get::<crate::contract::ContractBook>()?;
        let plan = self.shared.get::<crate::plan_gate::PlanGate>()?.current(&self.spec.session, turn, None)?;
        // A new plan starts the main agent's deviation counts, refusals and verdict afresh.
        let id = crate::protocol::AgentId(MAIN_AGENT.into());
        book.begin_plan(&id, &format!("{}:{turn}:{}:{}", self.spec.session.0, plan.revision, plan.summary));
        let tasks: Vec<Task> = serde_json::from_value(plan.tasks?).ok()?;
        let task = tasks.into_iter().find(|t| !t.write_set.is_empty())?;
        book.replace(crate::contract::Contract {
            agent: id.clone(),
            session: self.spec.session.clone(),
            task: Some(crate::protocol::TaskId(task.id)),
            intent: task.title.chars().take(400).collect(),
            write_set: task.write_set,
            tools: self.tools.iter().map(|t| t.def().name.clone()).collect(),
            acceptance: task.verification.into_iter().chain(task.commands).collect(),
            grants: Vec::new(),
            resolved: None,
            deviation: Some(policy),
        });
        cx.write_set = Some(Arc::new(book.get(&id)?.write_lease()));
        Some(id)
    }

    /// How many failures in a row of the last failed tool end the run.
    fn failure_limit(&self) -> u32 {
        self.tools.iter()
            .find(|t| t.def().name == self.failed_tool)
            .and_then(|t| t.repeat_limit())
            .unwrap_or(MAX_REPEAT_FAILURES)
    }

    /// True for a call of a known read-only tool that asks for no approval.
    fn may_share_range(&self, io: &TurnIo, id: &str, name: &str, input: &Value) -> bool {
        let Some(tool) = self.tools.iter().find(|t| t.def().name == name) else {
            return false;
        };
        tool.def().read_only
            && input.is_object()
            && tool.actions(input, &self.tool_cx(io, &CallId(id.to_string())))
                .is_ok_and(|actions| actions.iter().all(|a| a.ask.is_none()))
    }

    /// The gate's stop or kill verdict for this agent, once.
    fn halt_verdict(&self) -> Option<crate::contract::Halt> {
        let id = self.spec.agent.clone().unwrap_or_else(|| crate::protocol::AgentId(MAIN_AGENT.into()));
        let book = self.shared.get::<crate::contract::ContractBook>()?;
        let halt = book.halted(&id)?;
        // A subagent's verdict stays in the book for the run audit; the main agent's ends with its turn.
        if self.spec.agent.is_none() {
            book.clear_halt(&id);
        }
        Some(halt)
    }

    /// Hands the verdict to the manager (a subagent) and tells the user; the loop then ends the run.
    async fn apply_halt(&self, io: &TurnIo, turn: u32, halt: &crate::contract::Halt) {
        if let Some(id) = &self.spec.agent
            && let Some(manager) = self.shared.get::<crate::subagents::Manager>()
        {
            manager.halt(id, halt.clone());
        }
        io.emit(Event::Status {
            role: self.spec.role,
            task: None,
            verb: if halt.kill { "killed:" } else { "stopped:" }.into(),
            target: halt.why.clone(),
            reason: None,
        })
        .await;
        let mut fact = Fact::new(FactKind::Hook);
        fact.tool = Some("turn_stop".into());
        fact.detail = Some(json!({ "reason": "deviation", "detail": halt.summary() }));
        self.shared.facts.record(&self.spec.session, turn, fact);
    }

    #[allow(clippy::too_many_arguments)]
    fn log_call(
        &self,
        turn: u32,
        msg_id: &str,
        name: &str,
        input: &Value,
        out: Option<&ToolOutput>,
        status: ToolStatus,
        approval: Option<&str>,
        duration: Duration,
        content: &str,
    ) {
        let row = rows::ToolCall {
            id: new_id(),
            session_id: self.spec.session.0.clone(),
            message_id: (!msg_id.is_empty()).then(|| msg_id.to_string()),
            turn: i64::from(turn),
            tool: name.to_string(),
            server: None,
            input: input.to_string(),
            output: Some(content.to_string()),
            blob: out.and_then(|o| o.compression.as_ref()).and_then(|c| c.blob.clone()),
            status: crate::engine::enum_str(&status),
            approval: approval.map(str::to_owned),
            exit_code: out.and_then(|o| o.exit_code).map(i64::from),
            duration_ms: Some(duration.as_millis() as i64),
            created_at: now_ms(),
        };
        self.shared.db.submit(move |tx| rows::insert_tool_call(tx, &row));
    }

    fn denial_answer(&self, turn: u32, key: &DenialKey) -> Option<String> {
        self.denials.lock().unwrap_or_else(|p| p.into_inner()).answer(turn, key)
    }

    fn denial_refused(&self, turn: u32, key: DenialKey) {
        self.denials.lock().unwrap_or_else(|p| p.into_inner()).refused(turn, key);
    }

    fn denial_allowed(&self, turn: u32, key: &DenialKey) {
        self.denials.lock().unwrap_or_else(|p| p.into_inner()).allowed(turn, key);
    }

    fn denial_stop(&self) -> Option<String> {
        self.denials.lock().unwrap_or_else(|p| p.into_inner()).take_stop()
    }

    /// The refusal as the person reads it; the model reads its own text.
    async fn refused(&self, io: &TurnIo, action: &str, reason: &str) {
        io.emit(Event::Denied { action: action.to_string(), reason: plain_reason(reason) }).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn denied(
        &self,
        io: &TurnIo,
        msg_id: &str,
        id: &str,
        name: &str,
        target: &str,
        input: &Value,
        started: Instant,
        reason: String,
        ctx: Vec<String>,
    ) -> CallDone {
        let shown = plain_reason(&reason);
        self.denied_shown(io, msg_id, id, name, target, input, started, reason, &shown, ctx).await
    }

    /// The person's words for the rule the override gate refused one of `actions` by, if it holds one.
    fn rule_words(&self, actions: &[crate::tool::Action]) -> Option<String> {
        let gate = self.shared.get::<crate::overrides::OverrideGate>()?;
        let held = gate.pending().into_iter().find(|p| actions.iter().any(|a| a.display == p.action))?;
        rule_sentence(&held.rule)
    }

    /// [`Self::denied`] with the person's words given: the model still reads `denied: {reason}`.
    #[allow(clippy::too_many_arguments)]
    async fn denied_shown(
        &self,
        io: &TurnIo,
        msg_id: &str,
        id: &str,
        name: &str,
        target: &str,
        input: &Value,
        started: Instant,
        reason: String,
        shown: &str,
        ctx: Vec<String>,
    ) -> CallDone {
        io.emit(Event::Denied { action: target.to_string(), reason: shown.to_string() }).await;
        let text = format!("denied: {reason}");
        self.log_call(io.turn(), msg_id, name, input, None, ToolStatus::Denied, Some("deny"), started.elapsed(), &text);
        CallDone {
            part: Part::ToolResult {
                id: id.to_string(),
                content: text,
                is_error: true,
            },
            hook_ctx: ctx,
            output: None,
            mutating: false,
        }
    }

    /// One tool call through the call site: hooks, permission, approval, the call, events,
    /// the store row and `PostTool` hooks.
    async fn exec_call(&self, io: &TurnIo, msg_id: &str, id: String, name: String, input: Value) -> CallDone {
        let turn = io.turn();
        let call = CallId(id.clone());
        let started = Instant::now();
        let fail = |text: String, status: ToolStatus| {
            self.log_call(turn, msg_id, &name, &input, None, status, None, started.elapsed(), &text);
            CallDone {
                part: Part::ToolResult {
                    id: id.clone(),
                    content: text,
                    is_error: true,
                },
                hook_ctx: Vec::new(),
                output: None,
                mutating: false,
            }
        };

        // 1. Unknown tool, or input that is not an object.
        let Some(tool) = self.tools.iter().find(|t| t.def().name == name).cloned() else {
            self.refused(io, &name, &format!("there is no tool called {name}")).await;
            return fail(
                format!("unknown tool `{name}`; next: call one of the tools you were given"),
                ToolStatus::Failed,
            );
        };
        if !input.is_object() {
            self.refused(io, &name, "the input was not a JSON object").await;
            return fail(
                "tool input must be a JSON object; next: pass the arguments as one JSON object".into(),
                ToolStatus::Failed,
            );
        }

        // 2. PreTool hooks.
        let mut ctx = Vec::new();
        let pre = self
            .shared
            .hooks
            .fire(&HookEvent::PreTool {
                session: self.spec.session.clone(),
                turn,
                call: call.clone(),
                role: self.spec.role,
                tool: name.clone(),
                input: input.clone(),
            })
            .await;
        ctx.extend(pre.context.clone());
        let input = pre.input.clone().unwrap_or_else(|| input.clone());
        let mut cx = self.tool_cx(io, &call);
        // The deviation gate sees the main agent under its contract id; every other call as itself.
        let main = self.bind_main_contract(turn, &mut cx);
        let mut gate_cx = cx.clone();
        gate_cx.agent = main.clone().or_else(|| cx.agent.clone());
        let ask = IoAsk { io, call: call.clone(), lock: &self.approval_lock };
        let said = said_of(&input);
        let target = tool.target(&input);
        if pre.decision == Some(HookDecision::Deny) {
            let given = pre.reason.clone();
            let mut reason = pre.reason.unwrap_or_else(|| "denied by a hook".into());
            if !reason.contains("next:") {
                reason.push_str("; next: change the action the hook named, or ask the user");
            }
            let shown = match (&pre.by, &given) {
                (Some(by), Some(own)) => format!("The hook \"{by}\" refused this. {own}"),
                (Some(by), None) => format!("The hook \"{by}\" refused this."),
                _ => reason.clone(),
            };
            return self.denied_shown(io, msg_id, &id, &name, &target, &input, started, reason, &shown, ctx).await;
        }
        if !input.is_object() {
            self.refused(io, &name, "the input was not a JSON object").await;
            return fail(
                "tool input must be a JSON object; next: pass the arguments as one JSON object".into(),
                ToolStatus::Failed,
            );
        }

        // 3. What the call will do.
        let actions = match tool.actions(&input, &cx) {
            Ok(a) => a,
            // A guard refusal is shown like any other denial; bad arguments are a failed result.
            Err(ActionError::Refused { reason }) => {
                if reason.starts_with("outside write_set:")
                    && let Some(dev) = self.shared.get::<crate::contract::DeviationGate>()
                    && let Some(outcome) = if main.is_some() {
                        dev.on_write_refused_by_user(&gate_cx, &name, &input, &reason, said, &ask).await
                    } else {
                        dev.on_write_refused(&gate_cx, &name, &input, &reason, said).await
                    }
                {
                    if let crate::contract::Outcome::Refuse { reason } = outcome {
                        return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
                    }
                    dev.widen(&mut gate_cx);
                    cx.write_set = gate_cx.write_set.clone();
                    match tool.actions(&input, &cx) {
                        Ok(a) => a,
                        Err(ActionError::Refused { reason }) => {
                            return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
                        }
                        Err(ActionError::Invalid(e)) => return fail(e, ToolStatus::Failed),
                    }
                } else {
                    if reason.starts_with("outside write_set:")
                        && let Some(gate) = self.shared.get::<crate::gate::GateBridge>()
                        && let Err(reason) = crate::engine::WriteCheck::check(&*gate, &name, &input, &[], &cx).await
                    {
                        self.refused(io, &target, &reason).await;
                        return fail(format!("gate: {reason}"), ToolStatus::Failed);
                    }
                    return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
                }
            }
            Err(ActionError::Invalid(e)) => return fail(e, ToolStatus::Failed),
        };

        // 3a. Agent read globs, then (in the tool guard) write globs and the lease, then the contract.
        if let Err(ActionError::Refused { reason }) = crate::tools::guard::check_actions(&cx, &actions) {
            return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
        }

        // 3b. Task contract: a tool or shell command outside it, before the permission check.
        if let Some(dev) = self.shared.get::<crate::contract::DeviationGate>()
            && let Some(crate::contract::Outcome::Refuse { reason }) = if main.is_some() {
                dev.on_call_by_user(&gate_cx, &name, &actions, said, &ask).await
            } else {
                dev.on_call(&gate_cx, &name, &actions, said).await
            }
        {
            return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
        }

        // 4. Permission.
        let req = PermissionRequest {
            tool: &name,
            input: &input,
            actions: &actions,
            role: self.spec.role,
            mode: self.shared.mode(),
            root: &self.shared.root,
            write_set: self.spec.write_set.as_deref(),
            hook: pre.decision,
        };
        let verdict = self.shared.permissions.check_in(&self.spec.session.0, &req).await;
        if let Verdict::Deny { reason } = &verdict {
            // The gate's text names no rule; the rule is found among its pending refusals.
            let shown = reason
                .starts_with("override unavailable (no user)")
                .then(|| self.rule_words(&actions))
                .flatten()
                .unwrap_or_else(|| plain_reason(reason));
            return self
                .denied_shown(io, msg_id, &id, &name, &target, &input, started, reason.clone(), &shown, ctx)
                .await;
        }

        // 4b. Write checks (tools that write); refuse before asking for approval.
        if !tool.def().read_only {
            for check in &self.shared.write_checks {
                if let Err(reason) = check.check(&name, &input, &actions, &cx).await {
                    self.refused(io, &target, &reason).await;
                    return fail(format!("gate: {reason}"), ToolStatus::Failed);
                }
            }
        }

        // 5. Ask.
        let key = denial_key(&name, &target, &input, &actions);
        let approval = match verdict {
            Verdict::Allow { by } => {
                self.denial_allowed(turn, &key);
                by
            }
            Verdict::Deny { .. } => unreachable!("deny returned above"),
            Verdict::Ask { reason } => {
                if let Some(answer) = self.denial_answer(turn, &key) {
                    return self.denied(io, msg_id, &id, &name, &target, &input, started, answer, ctx).await;
                }
                if io.approvals() == Approvals::DenyAll {
                    let reason = "no one to approve (headless)".to_string();
                    self.denial_refused(turn, key);
                    return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
                }
                let action = actions.iter().map(|a| a.display.as_str()).collect::<Vec<_>>().join("; ");
                let prompting = self.approval_lock.lock().await;
                // A parallel call of the same action may have been refused while this one waited.
                if let Some(answer) = self.denial_answer(turn, &key) {
                    return self.denied(io, msg_id, &id, &name, &target, &input, started, answer, ctx).await;
                }
                let wait = keepalive::watch(&self.shared, &self.spec.session, io.events_tx());
                // A call that waited for another prompt shows none after an interrupt.
                let decision = if io.cancelled() {
                    ApprovalDecision::Deny
                } else {
                    io.ask(Some(call.clone()), action, reason).await
                };
                drop(wait);
                drop(prompting);
                if io.cancelled() {
                    let text = "cancelled by user".to_string();
                    self.log_call(turn, msg_id, &name, &input, None, ToolStatus::Cancelled, None, started.elapsed(), &text);
                    return CallDone {
                        part: Part::ToolResult {
                            id: id.clone(),
                            content: text,
                            is_error: true,
                        },
                        hook_ctx: ctx,
                        output: None,
                        mutating: false,
                    };
                }
                self.shared.permissions.observe(&req, decision);
                match decision {
                    ApprovalDecision::AllowOnce => {
                        self.denial_allowed(turn, &key);
                        Approval::AllowOnce
                    }
                    ApprovalDecision::AllowAlways => {
                        self.shared.permissions.remember(&req);
                        self.denial_allowed(turn, &key);
                        Approval::AllowAlways
                    }
                    ApprovalDecision::Deny => {
                        self.denial_refused(turn, key);
                        let reason = "denied by user".to_string();
                        return self.denied(io, msg_id, &id, &name, &target, &input, started, reason, ctx).await;
                    }
                }
            }
        };

        // 6. The call.
        self.phase(io, tool_phase(&name), Some(if name == "plan" { "planning".into() } else { target.clone() })).await;
        io.emit(Event::ToolStarted {
            call: call.clone(),
            role: self.spec.role,
            task: None,
            tool: name.clone(),
            target,
        })
        .await;
        let call_started = Instant::now();
        let wait = keepalive::watch(&self.shared, &self.spec.session, io.events_tx());
        let out = call_tool(&tool, input.clone(), &cx, io).await;
        drop(wait);
        let mutating = if let Some(gate) = self.shared.get::<crate::plan_gate::PlanGate>() {
            let mutating = gate.is_mutating(tool.def(), &actions);
            gate.after_call(tool.def(), &actions, &cx, out.status);
            mutating
        } else {
            !tool.def().read_only
        };
        let duration = call_started.elapsed();
        for d in &out.diffs {
            io.emit(Event::Diff {
                path: d.path.clone(),
                old: d.old.clone(),
                new: d.new.clone(),
            })
            .await;
        }
        for event in &out.events {
            io.emit(event.clone()).await;
        }
        if let Some(ms) = out.over_time {
            let span = plain_span(ms);
            let command = input["command"].as_str().unwrap_or(&name).split_whitespace().collect::<Vec<_>>().join(" ");
            let command: String = command.chars().take(120).collect();
            let message = trouble::build(
                &format!("Stopped after {span}: {command}"),
                &format!("A command may run for {span}."),
                "raise timeout_ms for the command, or end it with & to run it in the background",
            );
            io.emit(Event::Error { message }).await;
        }
        if let Some(text) = tail_of(&name, &out) {
            io.emit(Event::ToolTail { call: call.clone(), text }).await;
        }
        io.emit(Event::ToolFinished {
            call: call.clone(),
            status: out.status,
            duration_ms: duration.as_millis() as u64,
            summary: out.summary.clone(),
        })
        .await;
        self.log_call(turn, msg_id, &name, &input, Some(&out), out.status, Some(approval.as_str()), duration, &out.content);

        // 7. PostTool hooks.
        let touched: Vec<String> = out.touched.iter().map(|t| t.path.clone()).collect();
        let mut paths = touched.clone();
        for a in &actions {
            for p in &a.paths {
                if let Some(rel) = cx.rel(p)
                    && !paths.contains(&rel)
                {
                    paths.push(rel);
                }
            }
        }
        let (before, after) = match &out.compression {
            Some(c) => (c.bytes_before, c.bytes_after),
            None => (out.content.len() as u64, out.content.len() as u64),
        };
        if matches!(name.as_str(), "read" | "code")
            && out.status == ToolStatus::Ok
            && let Some(set) = &self.candidates
        {
            set.retire_call(&name, &input, &paths, self.shared.index.as_deref());
        }
        if matches!(name.as_str(), "edit" | "write" | "shell") && !(out.diffs.is_empty() && touched.is_empty()) {
            let memories = self
                .turn_sections
                .iter()
                .filter(|(section, _)| *section == DynamicSection::Memories)
                .flat_map(|(_, text)| crate::provenance::hook::memory_ids(text))
                .collect();
            crate::provenance::hook::stash(&self.spec.session, &call, &out.diffs, memories);
        }
        let post = self
            .shared
            .hooks
            .fire(&HookEvent::PostTool {
                session: self.spec.session.clone(),
                turn,
                call: call.clone(),
                role: self.spec.role,
                tool: name.clone(),
                input: input.clone(),
                status: out.status,
                exit_code: out.exit_code,
                summary: out.summary.clone(),
                error: out.error.clone(),
                paths,
                touched,
                bytes_before: Some(before),
                bytes_after: Some(after),
                compression: out.compression.as_ref().map(|c| c.method.as_str().to_string()),
            })
            .await;
        crate::engine::fire_memory_writes(&self.shared, &self.spec.session).await;
        ctx.extend(post.context);
        CallDone {
            part: Part::ToolResult {
                id,
                content: out.content.clone(),
                is_error: out.status != ToolStatus::Ok,
            },
            hook_ctx: ctx,
            output: Some(out),
            mutating,
        }
    }
}

enum Failure {
    Retry,
    End,
}

enum Ending {
    Done,
    Cancelled,
    Error(ProviderError),
}

// [SOT:help:trouble] What went wrong with the provider, in the form what, why, next.
fn provider_words(provider: &str, e: &ProviderError, tried: u32, arrived: Option<bool>, held: Option<(u64, u64)>, key_tail: Option<&str>) -> String {
    let times = |n: u32| if n == 1 { "1 time".to_string() } else { format!("{n} times") };
    let said = |message: &str| if message.is_empty() { "It gave no reason.".to_string() } else { format!("It said: \"{message}\"") };
    let thousands = |n: u64| if n >= 1000 { format!("{}k", n / 1000) } else { n.to_string() };
    match e {
        ProviderError::Auth => {
            let why = match key_tail {
                Some(tail) => format!("The key that ends in {tail} is not valid (401 or 403)."),
                None => "The key is not valid (401 or 403).".to_string(),
            };
            trouble::build(&format!("{provider} refused the key"), &why, "/providers to enter a new one")
        }
        ProviderError::RateLimited { .. } => trouble::build(
            &format!("{provider} allows no more requests for now"),
            "It asked teff to wait.",
            "wait a little, or /model to use another model",
        ),
        ProviderError::QuotaExhausted { .. } => {
            trouble::build(&format!("Your {provider} allowance is used up"), "The account has no allowance left.", "/model to use another model")
        }
        ProviderError::ContextTooLong => {
            let why = match held {
                Some((sent, window)) if window > 0 => format!("It holds {} tokens and the model takes {}.", thousands(sent), thousands(window)),
                _ => "The model could not take all of it.".to_string(),
            };
            trouble::build("The conversation is too long for this model", &why, "/compact to shrink it, or /new to start again")
        }
        ProviderError::BadRequest { message } => trouble::build(&format!("{provider} refused the request"), &said(message), "/model to use another model"),
        ProviderError::Server { status } => trouble::build(
            &format!("{provider} has a problem"),
            &format!("Its server answered {status}. teff tried {}.", times(tried)),
            "try again in a minute, or /model to use another model",
        ),
        ProviderError::Network { .. } => match arrived {
            Some(text) => trouble::build(
                "The connection broke while the answer came in",
                &format!("{} teff tried {}.", if text { "The text above is what arrived." } else { "Nothing arrived." }, times(tried)),
                "check the network, then send \"go on\"",
            ),
            None => trouble::build(
                &format!("{provider} could not be reached"),
                &format!("No answer came in. teff tried {}.", times(tried)),
                "check the network, then send the message again",
            ),
        },
        ProviderError::Decode { detail } => trouble::build(
            &format!("{provider} sent an answer teff cannot read"),
            &format!("The detail: {detail}"),
            "send the message again, or /model to use another model",
        ),
    }
}

/// The name a provider shows under: its catalogue name, else its id.
fn provider_name(id: &str) -> String {
    teff_provider::catalogue::embedded().providers.iter().find(|p| p.id == id).map_or_else(|| id.to_string(), |p| p.name.clone())
}

/// The reason of a pause by a limit: the providers named, no first part before it, and the same next step.
fn limit_reason(providers: &[String]) -> String {
    let (who, verb) = match providers {
        [] => ("Every model".to_string(), "allows"),
        [one] => (one.clone(), "allows"),
        many => (many.join(" and "), "allow"),
    };
    trouble::build(&format!("{who} {verb} no more requests before then. teff goes on by itself."), "", "wait")
}

/// The stop state after a pause by a limit used its retries: used up, else paused by a limit.
fn limit_stop_reason(providers: &[String], quota: bool) -> String {
    let (who, verb) = match providers {
        [] => ("Every model".to_string(), "allows"),
        [one] => (one.clone(), "allows"),
        many => (many.join(" and "), "allow"),
    };
    if quota {
        trouble::build(&format!("Your {who} allowance is used up"), "The account has no allowance left.", "/model to use another model")
    } else {
        trouble::build(
            "Paused by a limit",
            &format!("{who} {verb} no more requests before then. teff stopped retrying."),
            "/model to use another model",
        )
    }
}

/// Whether `e` is a rate limit or quota error, whether it names no reset, and whether it is a quota error.
fn limit_error(e: &ProviderError) -> Option<(bool, bool)> {
    match e {
        ProviderError::RateLimited { reset } => Some((reset.is_none(), false)),
        ProviderError::QuotaExhausted { reset } => Some((reset.is_none(), true)),
        _ => None,
    }
}

/// The normalised command the permission check compares: a wrapper replaced by the command inside it.
fn normalized_command(command: &str) -> String {
    match crate::policy::seen_segments(command, crate::policy::ShellKind::native()) {
        Ok(segs) if segs.len() == 1 && segs[0].redir_writes.is_empty() && !segs[0].unknown => segs[0].raw.clone(),
        _ => command.to_string(),
    }
}

/// The hash of a call's input; key order and the free-text `reason` do not make it another action.
fn input_hash(input: &Value) -> String {
    let mut input = input.clone();
    if let Some(map) = input.as_object_mut() {
        map.remove("reason");
    }
    input.sort_all_objects();
    crate::sha::sha256_hex(input.to_string().as_bytes())
}

/// The key of one refused action: tool, target and the normalised command; only a call that changes a file adds its input's hash.
fn denial_key(tool: &str, target: &str, input: &Value, actions: &[crate::tool::Action]) -> DenialKey {
    let mut commands: Vec<String> = Vec::new();
    for action in actions {
        for command in [action.command.as_deref(), action.source_command.as_deref()].into_iter().flatten() {
            let norm = normalized_command(command);
            if !commands.contains(&norm) {
                commands.push(norm);
            }
        }
    }
    let command = commands.join(" && ");
    let edits = actions.iter().any(|a| matches!(a.kind, crate::tool::ActionKind::Write | crate::tool::ActionKind::Delete));
    let input = (edits && command.is_empty()).then(|| input_hash(input));
    let target = if command.is_empty() { target.to_string() } else { command.clone() };
    DenialKey {
        tool: tool.to_string(),
        target,
        command,
        input,
    }
}

/// A refusal in words for the person; a rule is named, the user and the plan gate say so.
fn plain_reason(reason: &str) -> String {
    let head = reason.split("; next: ").next().unwrap_or(reason);
    if reason == "denied by user" {
        "You said no.".into()
    } else if let Some(rule) = head.strip_prefix("deny rule ") {
        deny_sentence(rule)
    } else if reason.starts_with("plan first:") {
        let shown = "teff asks for a plan before it changes a file.";
        match reason.split_once(" (rule: ").and_then(|(_, r)| r.split_once("), then retry.")) {
            Some((rule, _)) => format!("{shown} rule: {rule}"),
            None => shown.into(),
        }
    } else {
        reason.to_string()
    }
}

fn deny_sentence(pattern: &str) -> String {
    format!("Your rule \"{pattern}\" never allows this.")
}

/// The sentence for a refused rule by its `RuleId::as_str`; `None` for an id not known.
fn rule_sentence(rule: &str) -> Option<String> {
    use crate::overrides::RuleId;
    let id = match rule {
        "git.push.kind" => RuleId::GitPushKind,
        "git.push.never" => RuleId::GitPushNever,
        "git.protect_default" => RuleId::GitProtectDefault,
        other => return other.strip_prefix("deny:").map(deny_sentence),
    };
    Some(format!("Not allowed: {}.", id.label()))
}

/// A span of milliseconds as `1 second`, `2 minutes` or `1m 30s`.
fn plain_span(ms: u64) -> String {
    let secs = ms.div_ceil(1000);
    let unit = |n: u64, word: &str| if n == 1 { format!("{n} {word}") } else { format!("{n} {word}s") };
    match (secs / 60, secs % 60) {
        (0, s) => unit(s, "second"),
        (m, 0) => unit(m, "minute"),
        (m, s) => format!("{m}m {s}s"),
    }
}

/// `text` without escape sequences and control characters, cut to 400 characters.
fn clean_row(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.clone().next() == Some('[') {
                chars.next();
                for n in chars.by_ref() {
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
        } else if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim_end().chars().take(400).collect()
}

// [SOT:protocol:tool-tail] The last 5 rows of a failed tool; none for a success or a command that ended without an exit code (stopped, timed out).
fn tail_of(tool: &str, out: &ToolOutput) -> Option<String> {
    if out.status != ToolStatus::Failed || (tool == "shell" && out.exit_code.is_none()) {
        return None;
    }
    let body = if tool == "shell" { out.content.split_once('\n').map_or("", |(_, rest)| rest) } else { out.content.as_str() };
    let rows: Vec<String> = body.lines().filter(|l| !l.starts_with("[full output: blob ")).map(clean_row).filter(|l| !l.trim().is_empty()).collect();
    let from = rows.len().saturating_sub(5);
    (!rows.is_empty()).then(|| rows[from..].join("\n"))
}

enum Consumed {
    Done(Reply),
    Cancelled(Reply),
    Error(ProviderError, bool),
}

#[derive(Default)]
struct Assembly {
    text: String,
    thinking_text: String,
    thinking: Vec<Part>,
    /// index -> (id, name, argument text, ended)
    calls: BTreeMap<usize, (String, String, String, bool)>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    served: Option<String>,
    open: Option<TextKind>,
}

impl Assembly {
    /// Closes the open block when the kind changes.
    async fn switch_to(&mut self, io: &TurnIo, kind: TextKind) {
        if self.open.is_some_and(|k| k != kind) {
            self.close(io).await;
        }
        self.open = Some(kind);
    }

    async fn close(&mut self, io: &TurnIo) {
        if let Some(kind) = self.open.take() {
            io.emit(Event::Text {
                kind,
                text: String::new(),
                done: true,
            })
            .await;
        }
    }

    fn into_reply(self, cancelled: bool, latency_ms: u64, ttft_ms: Option<u64>) -> Reply {
        let mut parts = self.thinking;
        if !cancelled && parts.is_empty() && !self.thinking_text.is_empty() {
            parts.push(Part::Thinking {
                text: Some(self.thinking_text),
                opaque: None,
            });
        }
        if !self.text.is_empty() {
            parts.push(Part::Text(self.text.clone()));
        }
        let mut calls = Vec::new();
        for (id, name, args, ended) in self.calls.into_values() {
            // A call cut off mid-arguments is dropped.
            if cancelled && !ended {
                continue;
            }
            let input = if args.trim().is_empty() {
                Value::Object(Default::default())
            } else {
                serde_json::from_str(&args).unwrap_or(Value::String(args))
            };
            parts.push(Part::ToolCall {
                id: id.clone(),
                name: name.clone(),
                args: input.clone(),
            });
            calls.push((id, name, input));
        }
        Reply {
            parts,
            text: self.text,
            calls,
            usage: self.usage,
            stop: self.stop.unwrap_or(StopReason::EndTurn),
            served: self.served,
            key: ModelKey {
                provider: String::new(),
                model: String::new(),
            },
            entry: ModelEntry {
                id: String::new(),
                format: teff_provider::WireFormat::ChatCompletions,
                base_url: None,
                context: 0,
                max_output: 0,
                price: None,
                caps: Default::default(),
            },
            latency_ms,
            ttft_ms,
            retries: 0,
            cancelled,
        }
    }
}

/// Read/search/code are `Reading`, edit/write `Editing`, plan `Thinking`, others `Working`.
fn tool_phase(name: &str) -> ActivityPhase {
    match name {
        "read" | "search" | "code" => ActivityPhase::Reading,
        "edit" | "write" => ActivityPhase::Editing,
        "plan" => ActivityPhase::Thinking,
        _ => ActivityPhase::Working,
    }
}

fn catalogue_max_output(n: u64) -> Option<u32> {
    if n == 0 {
        None
    } else {
        Some(n.min(u32::MAX as u64) as u32)
    }
}

async fn call_tool(tool: &Arc<dyn Tool>, input: Value, cx: &ToolCx, io: &TurnIo) -> ToolOutput {
    let fut = tool.call(input, cx);
    tokio::pin!(fut);
    let mut cancel = io.cancel_rx();
    tokio::select! {
        out = &mut fut => out,
        () = async {
            wait_cancel(&mut cancel).await;
            tokio::time::sleep(CANCEL_GRACE).await;
        } => ToolOutput {
            status: ToolStatus::Cancelled,
            error: Some("cancelled by user".into()),
            events: Vec::new(),
            ..ToolOutput::ok("cancelled by user")
        },
    }
}

/// The agent id the main agent's contract is kept under.
const MAIN_AGENT: &str = "orchestrator-main";

/// The user, asked through the permission prompt, for a deviation of the main agent.
struct IoAsk<'a> {
    io: &'a TurnIo,
    call: CallId,
    lock: &'a tokio::sync::Mutex<()>,
}

impl crate::contract::UserAsk for IoAsk<'_> {
    fn ask<'a>(&'a self, action: String, why: String) -> futures_util::future::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if self.io.approvals() == Approvals::DenyAll {
                return Err("no one to approve (headless)".into());
            }
            let prompting = self.lock.lock().await;
            if self.io.cancelled() {
                return Err("cancelled".into());
            }
            let decision = self.io.ask(Some(self.call.clone()), action, why).await;
            drop(prompting);
            if self.io.cancelled() {
                return Err("cancelled".into());
            }
            match decision {
                ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways => Ok(()),
                ApprovalDecision::Deny => Err("denied by the user".into()),
            }
        })
    }
}

/// The reason a tool call gives for itself: its `reason` argument.
fn said_of(input: &Value) -> Option<&str> {
    input.get("reason").and_then(Value::as_str)
}

fn cancelled_result(id: &str) -> Part {
    Part::ToolResult {
        id: id.to_string(),
        content: "cancelled by user".into(),
        is_error: true,
    }
}

fn add_usage(total: &mut Usage, u: &Usage) {
    total.input += u.input;
    total.output += u.output;
    total.cache_read += u.cache_read;
    total.cache_write += u.cache_write;
    total.reasoning += u.reasoning;
    total.cache_write_known &= u.cache_write_known;
    if let Some(c) = u.cost_usd {
        *total.cost_usd.get_or_insert(0.0) += c;
    }
}

/// The text stored in the `content` column of a message.
pub(crate) fn join_text(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.clone()),
            Part::Image(image) => Some(format!("[image {}x{}]", image.width, image.height)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn join_results(parts: &[Part]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod limit_pause {
    use super::limit_reason;
    use crate::trouble;

    /// Fails before the unit: the reason began `Paused by a limit` and said `No model`, naming no provider.
    #[test]
    fn a_pause_by_a_limit_names_the_providers() {
        let next = "wait";
        assert_eq!(
            limit_reason(&["Acme".to_string()]),
            trouble::build("Acme allows no more requests before then. teff goes on by itself.", "", next)
        );
        assert_eq!(
            limit_reason(&["Acme".to_string(), "Globex".to_string()]),
            trouble::build("Acme and Globex allow no more requests before then. teff goes on by itself.", "", next)
        );
    }
}
