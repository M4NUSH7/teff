//! The wave engine: waves from the plan, the wave gate, one review and fix pass per wave, ship and CI (22/01).

use teff_gate::plan::Plan;

use crate::config::WavesCfg;
use crate::git::waves::ShipOutcome;

pub mod gate;
pub mod plan;
pub mod run;
pub mod turn;
pub mod view;

pub use plan::plan_waves;

/// One wave: task ids that run together, and the commit the wave started from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wave {
    /// `W<n>`, numbered within the plan.
    pub id: String,
    pub tasks: Vec<String>,
    /// Filled when the wave starts (S2 `start_wave`).
    pub base_sha: String,
}

/// The ordered waves of a plan and the size-rule findings (`waves.enforce`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WavePlan {
    pub waves: Vec<Wave>,
    pub findings: Vec<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WaveError {
    #[error("task {task} names unknown task {after} in after")]
    UnknownAfter { task: String, after: String },
    #[error("tasks form a cycle through after: {}", .0.join(" -> "))]
    Cycle(Vec<String>),
    #[error("wave plan refused: {0}")]
    Refused(String),
}

/// One wave-gate or per-task check result, for DoD ticks and the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckOutcome {
    /// The task the check belongs to; `None` for a wave-wide check.
    pub task: Option<String>,
    pub command: String,
    pub passed: bool,
}

// [SOT:wf:wave-hooks] S1 hooks the wave engine calls in order; every method defaults to nothing.
pub trait WaveHooks: Send + Sync {
    fn on_start(&self, _plan: &Plan, _wave: &Wave) {}
    fn on_task_done(&self, _wave: &Wave, _task: &str, _passed: bool) {}
    fn on_gate(&self, _plan: &Plan, _wave: &Wave, _checks: &[CheckOutcome]) {}
    fn on_review(&self, _wave: &Wave, _issues: usize) {}
    fn on_ship(&self, _wave: &Wave, _outcome: &ShipOutcome) {}
}

/// Whether a plan runs in waves: `waves.enabled` and at least `waves.min_tasks` tasks.
pub fn qualifies(plan: &Plan, cfg: &WavesCfg) -> bool {
    cfg.enabled && plan.tasks.len() >= cfg.min_tasks as usize
}
