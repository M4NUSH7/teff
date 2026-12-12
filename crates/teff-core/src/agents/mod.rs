//! Agents defined in `workflow.toml`: definitions, base ceilings, access and resolution (ADR 0029).

use serde::{Deserialize, Serialize};

use crate::config::ModelRef;
use crate::contract::DeviationOverride;
use crate::protocol::Role;
use crate::subagents::SubRole;

mod access;
pub mod bundled;
mod ceiling;
pub mod files;
pub mod layers;
pub mod migrate;
mod resolve;
pub mod trust;
pub mod trust_cmd;

pub use access::{Access, Network};
pub use ceiling::ceiling;
pub use resolve::{builtin, check, def_of, defined, resolve, resolve_checked};

/// The built-in role an agent derives from; it sets the ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    Orchestrator,
    Implementor,
    Worker,
    Explore,
    Reviewer,
    Utility,
}

impl Base {
    /// The six built-ins, which are also the names of the default entries.
    pub const ALL: [Base; 6] = [Base::Orchestrator, Base::Implementor, Base::Worker, Base::Explore, Base::Reviewer, Base::Utility];

    pub fn name(self) -> &'static str {
        match self {
            Base::Orchestrator => "orchestrator",
            Base::Implementor => "implementor",
            Base::Worker => "worker",
            Base::Explore => "explore",
            Base::Reviewer => "reviewer",
            Base::Utility => "utility",
        }
    }

    pub fn parse(text: &str) -> Option<Base> {
        Base::ALL.into_iter().find(|b| b.name() == text)
    }

    /// The role that picks the model and the prompt; `explore` answers from the worker's.
    pub fn role(self) -> Role {
        match self {
            Base::Orchestrator => Role::Orchestrator,
            Base::Implementor => Role::Implementor,
            Base::Worker | Base::Explore => Role::Worker,
            Base::Reviewer => Role::Reviewer,
            Base::Utility => Role::Utility,
        }
    }

    /// The spawn role of the base; the orchestrator is not spawnable.
    pub fn sub_role(self) -> Option<SubRole> {
        match self {
            Base::Implementor => Some(SubRole::Implementor),
            Base::Worker => Some(SubRole::Worker),
            Base::Explore => Some(SubRole::Explore),
            Base::Reviewer => Some(SubRole::Reviewer),
            Base::Orchestrator => None,
            Base::Utility => Some(SubRole::Utility),
        }
    }

    /// The display initial when an entry sets no `id_prefix`.
    pub fn initial(self) -> char {
        self.name().chars().next().map_or('A', |c| c.to_ascii_uppercase())
    }
}

impl From<SubRole> for Base {
    fn from(role: SubRole) -> Base {
        match role {
            SubRole::Explore => Base::Explore,
            SubRole::Worker => Base::Worker,
            SubRole::Implementor => Base::Implementor,
            SubRole::Reviewer => Base::Reviewer,
            SubRole::Utility => Base::Utility,
        }
    }
}

/// How a sub-agent's reply is shaped; the harness checks the reply against it before the lead sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReturnShape {
    Ranges,
    Verdict,
    Record,
    Text,
}

impl ReturnShape {
    /// The shape each spawn role returns.
    pub fn of_role(role: SubRole) -> ReturnShape {
        match role {
            SubRole::Explore => ReturnShape::Ranges,
            SubRole::Reviewer => ReturnShape::Verdict,
            SubRole::Worker | SubRole::Implementor => ReturnShape::Record,
            SubRole::Utility => ReturnShape::Text,
        }
    }
}

// [SOT:agents:def] One `[agents.<name>]` table as written; every key optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentDef {
    pub base: Option<Base>,
    pub description: Option<String>,
    pub models: Option<Vec<ModelRef>>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    pub skills: Option<Vec<String>>,
    pub tools: Option<Vec<String>>,
    pub read: Option<Vec<String>>,
    pub write: Option<Vec<String>>,
    pub exec: Option<Vec<String>>,
    pub network: Option<Network>,
    pub mcp: Option<Vec<String>>,
    pub max_turns: Option<u32>,
    pub budget_usd: Option<f64>,
    pub budget_tokens: Option<u64>,
    pub deviation: Option<DeviationOverride>,
    pub may_spawn: Option<Vec<String>>,
    pub id_prefix: Option<char>,
    /// Set by the agent file parser; the layers carry them to `resolve` as JSON, so they are not skipped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returns: Option<ReturnShape>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slash: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawnable: Option<bool>,
    /// Inline prompt text of an agent file (`prompt`); `prompt` above stays the prompt file path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_text: Option<String>,
}

/// An agent after layering, defaults from its base and the ceiling clamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectiveAgent {
    pub name: String,
    pub base: Base,
    pub description: String,
    pub models: Vec<ModelRef>,
    pub effort: String,
    /// A prompt file path that wins over the role file body.
    pub prompt: Option<String>,
    pub skills: Vec<String>,
    pub access: Access,
    pub max_turns: u32,
    pub budget_usd: Option<f64>,
    pub budget_tokens: Option<u64>,
    pub deviation: Option<DeviationOverride>,
    pub may_spawn: Vec<String>,
    pub id_prefix: char,
    pub returns: ReturnShape,
    /// Whether the agent has a `/name` command.
    pub slash: bool,
    /// Whether the lead may start the agent with the spawn tool.
    pub spawnable: bool,
    /// Inline prompt text that wins over the role file body.
    pub prompt_text: Option<String>,
}

/// Why an agent name did not resolve.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("unknown agent `{0}`")]
    Unknown(String),
    #[error("agents.{name}: {message}")]
    Invalid { name: String, message: String },
}
