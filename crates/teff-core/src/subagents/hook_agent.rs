//! Agent hooks: a `[[hooks]]` entry with `agent = "name"` starts that agent at depth 1 on a boundary event.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_store::Db;

use super::Manager;
use crate::config;
use crate::engine::EngineBuilder;
use crate::hookrun::HookRunner;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::session::Prepared;

/// The most a hook-started agent may spend, in USD, when its file sets no budget.
pub const HOOK_AGENT_BUDGET_USD: f64 = 0.10;

// [SOT:hooks:agent-run] The valid agent hooks of the config and the manager that starts their agents.
pub struct AgentHooks;

impl AgentHooks {
    /// `runner` holds the status rows the runs report to; `db` receives the error rows.
    pub fn new(manager: Arc<Manager>, hooks: Vec<config::Hook>, runner: Option<Arc<HookRunner>>, db: Option<Arc<Db>>) -> Self {
        let _ = (manager, hooks, runner, db);
        unimplemented!("45-14b: AgentHooks::new")
    }
}

impl Hook for AgentHooks {
    fn name(&self) -> &str {
        "agent-hooks"
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        let _ = (kind, tool);
        unimplemented!("45-14b: AgentHooks::wants")
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        let _ = ev;
        unimplemented!("45-14b: AgentHooks::run")
    }
}

/// Adds the `agent-hooks` hook when the config holds a valid agent hook; the manager comes from the builder.
pub fn register(b: &mut EngineBuilder, p: &Prepared) {
    let _ = (b, p);
}
