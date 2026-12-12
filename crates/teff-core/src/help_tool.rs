//! The `help` tool: the generated reference for one topic, offered to the orchestrator only and costing tokens only when called.

use std::sync::Arc;

use crate::config::schema::Registry;
use crate::engine::EngineBuilder;
use crate::session::Prepared;
use crate::tool::{AgentInfo, Tool, ToolProvider};

// [SOT:help:tool] Provides `help` to the depth-0 orchestrator.
pub struct HelpTools;

impl HelpTools {
    pub fn new() -> Self {
        HelpTools
    }
}

impl Default for HelpTools {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolProvider for HelpTools {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let _ = agent;
        unimplemented!("45-15a: HelpTools::tools")
    }
}

/// The topic list `help()` returns, built from `registry`, `HookKind::ALL`, `AGENT_FILE_KEYS` and the primaries.
pub fn topics(registry: &Registry) -> String {
    let _ = registry;
    unimplemented!("45-15a: topics")
}

/// The reference for one topic, cut to 600 tokens; an unknown topic is an error naming the nearest ones.
pub fn answer(registry: &Registry, topic: &str) -> Result<String, String> {
    let _ = (registry, topic);
    unimplemented!("45-15a: answer")
}

/// Registers the tool in the engine's tool list.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let _ = (b, p);
}
