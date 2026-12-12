//! Deviation policy: reasons, unapproved-deviation action and the stop threshold (ADR 0031).

use serde::{Deserialize, Serialize};

use crate::config::schema::Enforce;

/// What happens when a deviation is not approved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnUnapproved {
    Refuse,
    Stop,
    Kill,
}

// [SOT:contract:policy] Deviation policy: reason enforcement, unapproved action, stop threshold, main-agent contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviationPolicy {
    pub require_reason: Enforce,
    pub on_unapproved: OnUnapproved,
    pub stop_after: u32,
    pub main_contract: bool,
}

impl Default for DeviationPolicy {
    fn default() -> Self {
        DeviationPolicy {
            require_reason: Enforce::Warn,
            on_unapproved: OnUnapproved::Refuse,
            stop_after: 3,
            main_contract: false,
        }
    }
}

/// A per-agent override: each set key replaces the policy's value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviationOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_reason: Option<Enforce>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_unapproved: Option<OnUnapproved>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_after: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_contract: Option<bool>,
}

impl DeviationOverride {
    /// The policy with this override's set keys applied.
    pub fn apply(&self, base: &DeviationPolicy) -> DeviationPolicy {
        DeviationPolicy {
            require_reason: self.require_reason.unwrap_or(base.require_reason),
            on_unapproved: self.on_unapproved.unwrap_or(base.on_unapproved),
            stop_after: self.stop_after.unwrap_or(base.stop_after),
            main_contract: self.main_contract.unwrap_or(base.main_contract),
        }
    }
}

/// The policy of the main agent, and what every other agent starts from: the built-in one with `[agents.orchestrator].deviation`.
pub fn main_policy(settings: &crate::config::Settings) -> DeviationPolicy {
    let over = crate::agents::resolve("orchestrator", settings).ok().and_then(|e| e.deviation);
    DeviationPolicy::default().resolved(over.as_ref())
}

/// Shortest reason, in characters, that `require_reason` accepts.
pub const REASON_MIN: usize = 10;

impl DeviationPolicy {
    /// The policy an agent runs under: this one with the agent's override applied key by key.
    pub fn resolved(&self, over: Option<&DeviationOverride>) -> DeviationPolicy {
        over.map_or(*self, |o| o.apply(self))
    }

    /// Whether `said` is a usable reason: at least `REASON_MIN` characters once trimmed.
    pub fn reason_ok(said: Option<&str>) -> bool {
        said.is_some_and(|s| s.trim().chars().count() >= REASON_MIN)
    }
}

/// An unapproved deviation kept for the audit: what was attempted and whether it gave no reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnapprovedNote {
    pub what: String,
    pub no_reason: bool,
}

/// An agent that reached `stop_after` unapproved deviations: the manager stops or kills it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halt {
    /// `<n> unapproved deviations: <what>; <what>`, the text of the run's summary after `stopped:` or `killed:`.
    pub why: String,
    pub kill: bool,
}

impl Halt {
    /// The run summary: `killed: <why>` or `stopped: <why>`.
    pub fn summary(&self) -> String {
        format!("{}: {}", if self.kill { "killed" } else { "stopped" }, self.why)
    }
}
