//! Agent hooks: a `[[hooks]]` entry with `agent = "name"` starts that agent at depth 1 on a boundary event.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use futures_util::future::BoxFuture;
use teff_store::{Db, new_id, now_ms, rows};

use super::{Manager, Pending, SpawnRequest};
use crate::agents;
use crate::config;
use crate::engine::EngineBuilder;
use crate::hookrun::HookRunner;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::AgentId;
use crate::session::Prepared;

/// The most a hook-started agent may spend, in USD, when its file sets no budget.
pub const HOOK_AGENT_BUDGET_USD: f64 = 0.10;
/// How many characters of the event JSON go into the goal.
const GOAL_CHARS: usize = 4000;
/// How many characters of the summary become the status detail.
const DETAIL_CHARS: usize = 200;

// [SOT:hooks:agent-run] The valid agent hooks of the config and the manager that starts their agents.
pub struct AgentHooks {
    hooks: Vec<config::Hook>,
    runs: Arc<Runs>,
}

/// What the background runs share with the hook.
struct Runs {
    manager: Arc<Manager>,
    runner: Option<Arc<HookRunner>>,
    db: Option<Arc<Db>>,
    /// The hooks with a run going, by index.
    running: Mutex<HashSet<usize>>,
    /// The agents hooks started; their events start nothing.
    started: Mutex<HashSet<AgentId>>,
}

impl AgentHooks {
    /// `runner` holds the status rows the runs report to; `db` receives the error rows without a runner.
    pub fn new(manager: Arc<Manager>, hooks: Vec<config::Hook>, runner: Option<Arc<HookRunner>>, db: Option<Arc<Db>>) -> Self {
        let hooks = hooks.into_iter().filter(|h| h.agent.is_some() && h.problem().is_none()).collect();
        let runs = Runs { manager, runner, db, running: Mutex::default(), started: Mutex::default() };
        AgentHooks { hooks, runs: Arc::new(runs) }
    }
}

impl Hook for AgentHooks {
    fn name(&self) -> &str {
        "agent-hooks"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        self.hooks.iter().any(|h| kind_of(h.event) == kind)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if self.runs.comes_from_hook_agent(ev) {
                return HookReply::default();
            }
            let kind = ev.kind();
            for (i, hook) in self.hooks.iter().enumerate().filter(|(_, h)| kind_of(h.event) == kind) {
                let Some(name) = hook.agent.clone() else { continue };
                if !lock(&self.runs.running).insert(i) {
                    self.runs.record(&name, kind, 0, true, "skipped: previous run still going".into());
                    continue;
                }
                let (runs, ev) = (self.runs.clone(), ev.clone());
                tokio::spawn(async move {
                    let began = Instant::now();
                    let (ok, detail) = runs.start(&name, &ev).await;
                    lock(&runs.running).remove(&i);
                    runs.record(&name, kind, began.elapsed().as_millis() as u64, ok, detail);
                });
            }
            HookReply::default()
        })
    }
}

impl Runs {
    /// Whether the event comes from an agent a hook started.
    fn comes_from_hook_agent(&self, ev: &HookEvent) -> bool {
        let started = lock(&self.started);
        match ev {
            HookEvent::SubagentStop { agent, .. } => started.contains(agent),
            _ => self.manager.known().iter().any(|k| k.session == *ev.session() && started.contains(&k.agent)),
        }
    }

    /// One run to its end: whether it went well, and the status detail.
    async fn start(&self, name: &str, ev: &HookEvent) -> (bool, String) {
        let pending = match self.submit(name, ev) {
            Ok(pending) => pending,
            Err(outcome) => return outcome,
        };
        let result = pending.result().await;
        (result.ok, cut(&result.summary, DETAIL_CHARS))
    }

    /// Submits the agent, or says why it does not start.
    fn submit(&self, name: &str, ev: &HookEvent) -> Result<Pending, (bool, String)> {
        let not_ready = || (false, "the engine is not ready".to_string());
        let shared = self.manager.shared().ok_or_else(not_ready)?;
        let entry = agents::resolve(name, &shared.settings).map_err(|e| (false, e.to_string()))?;
        let role = entry
            .base
            .sub_role()
            .ok_or_else(|| (false, format!("agent `{name}` has base {} and cannot be started by a hook", entry.base.name())))?;
        // A writer is skipped, never queued, while another agent holds the lease.
        if role.writes() && !entry.access.write.is_empty() {
            let leases = self.manager.leases();
            let probe = AgentId("agent-hooks".into());
            leases.extend(&probe, name).map_err(|holder| (true, format!("skipped: write lease held by {}", holder.0)))?;
            leases.release(&probe);
        }
        let cx = self.manager.cx_of_session(ev.session()).ok_or_else(not_ready)?.with_default_budget(HOOK_AGENT_BUDGET_USD);
        let json = serde_json::to_string(ev).unwrap_or_default();
        let request = SpawnRequest {
            agent: Some(name.to_string()),
            role,
            goal: format!("hook {}: {}", ev.kind().as_str(), cut(&json, GOAL_CHARS)),
            context: Vec::new(),
            write_set: Vec::new(),
            checks: Vec::new(),
            commands: Vec::new(),
            task: None,
        };
        // Held across the submit, so the agent's own stop event finds its id.
        let mut started = lock(&self.started);
        let pending = self.manager.submit(cx, request);
        started.insert(pending.agent.clone());
        Ok(pending)
    }

    fn record(&self, agent: &str, kind: HookKind, ms: u64, ok: bool, detail: String) {
        if let Some(runner) = &self.runner {
            runner.record_agent(agent, kind, ms, ok, Some(detail));
        } else if !ok && let Some(db) = &self.db {
            let row = rows::ErrorRow {
                id: new_id(),
                session_id: None,
                kind: "hook".into(),
                code: Some("hook".into()),
                message: format!("agent hook `{agent}` failed on {}", kind.as_str()),
                context: Some(detail),
                created_at: now_ms(),
            };
            db.submit(move |tx| rows::insert_error(tx, &row));
        }
    }
}

/// Adds the `agent-hooks` hook when the config holds a valid agent hook; the manager comes from the builder.
pub fn register(b: &mut EngineBuilder, p: &Prepared) {
    let Some(manager) = b.get::<Manager>() else { return };
    let hook = AgentHooks::new(manager, p.settings.config.hooks.clone(), b.get::<HookRunner>(), b.db().cloned());
    if !hook.hooks.is_empty() {
        b.hook(Arc::new(hook));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn kind_of(e: config::HookEvent) -> HookKind {
    match e {
        config::HookEvent::SessionStart => HookKind::SessionStart,
        config::HookEvent::UserPrompt => HookKind::UserPrompt,
        config::HookEvent::PreTool => HookKind::PreTool,
        config::HookEvent::PostTool => HookKind::PostTool,
        config::HookEvent::GateResult => HookKind::GateResult,
        config::HookEvent::SubagentStart => HookKind::SubagentStart,
        config::HookEvent::SubagentStop => HookKind::SubagentStop,
        config::HookEvent::PreGit => HookKind::PreGit,
        config::HookEvent::PreCompact => HookKind::PreCompact,
        config::HookEvent::TurnEnd => HookKind::TurnEnd,
        config::HookEvent::SessionEnd => HookKind::SessionEnd,
        config::HookEvent::Checkpoint => HookKind::Checkpoint,
        config::HookEvent::MemoryWrite => HookKind::MemoryWrite,
    }
}
