//! Task contracts: what a subagent was asked to do, and the check that pauses an action outside it (ADR 0015).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::agents::EffectiveAgent;
use crate::engine::EngineBuilder;
use crate::protocol::{AgentId, SessionId, TaskId};
use crate::session::Prepared;
use crate::subagents::{Manager, SpawnRequest};
use crate::tool::WriteSet;

mod book;
mod card;
mod gate;
pub mod policy;
mod shell;

pub use crate::protocol::Decision as DeviationDecision;
pub use book::{BookError, ContractBook};
pub use gate::{Deviation, DeviationGate, Outcome, UserAsk};
pub use policy::{DeviationOverride, DeviationPolicy, Halt, OnUnapproved, UnapprovedNote, main_policy};

const INTENT_MAX: usize = 400;

// [SOT:contract:model] A subagent's contract: intent, write set, tools, acceptance commands and later grants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contract {
    pub agent: AgentId,
    /// The parent orchestrator session; messages are addressed there.
    pub session: SessionId,
    pub task: Option<TaskId>,
    /// The brief goal, cut to 400 chars.
    pub intent: String,
    /// Project-relative files or folders ending in `/`.
    pub write_set: Vec<String>,
    /// Tool names the agent was given at spawn.
    pub tools: Vec<String>,
    /// `TaskPlan.verification` as passed in `SpawnRequest.checks`.
    pub acceptance: Vec<String>,
    /// Exact project-relative files approved later.
    pub grants: Vec<String>,
    /// The resolved agent entry (21/02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<EffectiveAgent>,
    /// The deviation policy in force for this agent (21/03).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deviation: Option<DeviationPolicy>,
}

impl Contract {
    pub fn from_request(agent: &AgentId, parent: &SessionId, req: &SpawnRequest, tools: &[String]) -> Contract {
        Contract {
            agent: agent.clone(),
            session: parent.clone(),
            task: req.task.clone(),
            intent: req.goal.chars().take(INTENT_MAX).collect(),
            write_set: if req.role.writes() { req.write_set.clone() } else { Vec::new() },
            tools: tools.to_vec(),
            acceptance: req.checks.clone(),
            grants: Vec::new(),
            resolved: None,
            deviation: None,
        }
    }

    /// The write set or a grant covers `rel`.
    pub fn allows_write(&self, rel: &str) -> bool {
        self.write_lease().allows(rel)
    }

    // [SOT:contract:commands] A shell command is in the contract when it is an acceptance check or on the inspection list.
    pub fn shell_in_contract(&self, command: &str) -> bool {
        shell::in_contract(command.trim(), &self.acceptance)
    }

    /// The write set and every grant, as one set.
    pub(crate) fn write_lease(&self) -> WriteSet {
        WriteSet { entries: self.write_set.iter().chain(&self.grants).cloned().collect() }
    }
}

/// Builds the contract book and the deviation gate; a missing piece leaves the gate absent.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(db), Some(mailbox), Some(asker), Some(manager)) =
        (b.db().cloned(), b.get::<crate::mailbox::Mailbox>(), b.get::<teff_gate::ask::Asker>(), b.get::<Manager>())
    else {
        return;
    };
    let book = Arc::new(ContractBook::new(db));
    let gate = DeviationGate::new(asker, (*mailbox).clone(), book.clone(), Arc::new(p.settings.clone()), manager.leases());
    b.put(book);
    b.put(Arc::new(gate));
}
