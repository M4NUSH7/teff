//! The `message` tool: agents ask the orchestrator, the orchestrator answers, redirects or stops (ADR 0015).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::contract::{ContractBook, DeviationGate};
use crate::mailbox::Mailbox;
use crate::protocol::{AgentId, Role};
use crate::subagents::Manager;
use crate::tool::{AgentInfo, Tool, ToolProvider};

mod agent_side;
mod digest;
mod orch_side;
mod wait;

pub use agent_side::OVERRIDE_DEFAULT;
pub use digest::MessagesPart;
pub use wait::WaiterProbe;
pub(crate) use wait::{paused_text, unseen_from};

/// What both sides of the tool share.
#[derive(Clone)]
pub(crate) struct Core {
    pub mailbox: Mailbox,
    pub manager: Arc<Manager>,
    gate: Option<Arc<DeviationGate>>,
    book: Option<Arc<ContractBook>>,
    /// When each agent last had a progress note stored.
    progress: Arc<Mutex<HashMap<AgentId, Instant>>>,
}

impl Core {
    /// The gate and the book are wired after the manager, so they are found through the engine when not given.
    pub fn gate(&self) -> Option<Arc<DeviationGate>> {
        self.gate.clone().or_else(|| self.manager.shared().and_then(|s| s.get::<DeviationGate>()))
    }

    pub fn book(&self) -> Option<Arc<ContractBook>> {
        self.book.clone().or_else(|| self.manager.shared().and_then(|s| s.get::<ContractBook>()))
    }
}

// [SOT:msg:tool] The `message` tool: the agent side asks and reports, the orchestrator side answers, redirects and stops.
pub struct MessageTools {
    core: Core,
}

impl MessageTools {
    pub fn new(mailbox: Mailbox, manager: Arc<Manager>) -> Self {
        Self { core: Core { mailbox, manager, gate: None, book: None, progress: Arc::new(Mutex::new(HashMap::new())) } }
    }

    /// Uses this gate instead of looking it up in the engine.
    pub fn with_gate(mut self, gate: Arc<DeviationGate>) -> Self {
        self.core.gate = Some(gate);
        self
    }

    /// Uses this contract book instead of looking it up in the engine.
    pub fn with_book(mut self, book: Arc<ContractBook>) -> Self {
        self.core.book = Some(book);
        self
    }
}

impl ToolProvider for MessageTools {
    /// Depth 1 gets the agent side; the orchestrator at depth 0 gets the answering side; nothing else gets any.
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 1 {
            vec![Arc::new(agent_side::AgentMessage::new(self.core.clone()))]
        } else if agent.depth == 0 && agent.role == Role::Orchestrator {
            vec![Arc::new(orch_side::OrchMessage::new(self.core.clone()))]
        } else {
            Vec::new()
        }
    }
}

/// Runs a store call off the async threads.
pub(crate) async fn off<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
