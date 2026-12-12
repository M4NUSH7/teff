//! `[kernel]`: the run kernel's keys; it is off by default.

use serde::{Deserialize, Serialize};

// [SOT:kernel:cfg] `workflow.kernel` keys (seam S4); `enabled = false` keeps every existing behaviour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KernelCfg {
    pub enabled: bool,
    /// P(needs a plan) from which a request is `Large`.
    pub plan_at: f64,
    pub check_rounds: u32,
    pub verify_rounds: u32,
    pub loop_repeat: u32,
    pub loop_idle_turns: u32,
    /// Window assumed for a model whose catalogue entry has none.
    pub window_assumed: u64,
    pub keepalive: bool,
    pub keepalive_max: u32,
    pub idle_compact: bool,
    pub idle_min_use: f64,
    pub parallel_reads: u32,
    pub evidence_blob_kib: u32,
    /// `on` climbs the escalation ladder when a milestone's rounds run out; `off` pauses as before.
    pub escalate: String,
}

impl Default for KernelCfg {
    fn default() -> Self {
        Self {
            enabled: false,
            plan_at: 0.65,
            check_rounds: 3,
            verify_rounds: 3,
            loop_repeat: 3,
            loop_idle_turns: 4,
            window_assumed: 64_000,
            keepalive: true,
            keepalive_max: 6,
            idle_compact: true,
            idle_min_use: 0.30,
            parallel_reads: 8,
            evidence_blob_kib: 64,
            escalate: "on".into(),
        }
    }
}
