//! `workflow.agents.*`: limits and defaults of the agent mailbox and task contracts (ADR 0015).

use serde::{Deserialize, Serialize};

// [SOT:agents:config] The `workflow.agents.*` keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsCfg {
    /// Seconds a blocking message waits for an answer; 0 applies the default at once.
    pub message_timeout_s: u32,
    /// Messages one agent may post in a session, all kinds.
    pub max_messages_per_agent: u32,
    pub max_deviations_per_agent: u32,
    /// Ask the judge before escalating a deviation.
    pub deviation_judge: bool,
    /// Which judge tier may allow a deviation alone: `remote`, `any` or `never`.
    pub deviation_auto_allow: String,
    pub audit: bool,
    /// Open messages listed in the orchestrator digest.
    pub digest_max: u32,
}

impl Default for AgentsCfg {
    fn default() -> Self {
        Self {
            message_timeout_s: 120,
            max_messages_per_agent: 12,
            max_deviations_per_agent: 6,
            deviation_judge: true,
            deviation_auto_allow: "remote".into(),
            audit: true,
            digest_max: 5,
        }
    }
}
