//! Compaction at the finest point that keeps the history valid: after a tool batch, at a model change or a checkpoint.

use crate::agent::Agent;
use crate::engine::TurnIo;
use crate::lifecycle::Cut;

use super::types::PauseReason;

/// What `decide` looks at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundaryInput {
    pub used: f32,
    pub compact_at: f32,
    pub compact_hard: f32,
    pub at_checkpoint: bool,
    pub model_changed: bool,
    pub scheduled: bool,
}

/// What the boundary does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryAction {
    Nothing,
    Schedule,
    CompactNow(Cut),
}

/// Everything `apply` needs at one boundary.
pub struct BoundaryCx<'a> {
    pub agent: &'a mut Agent,
    pub io: &'a TurnIo,
    pub turn: u32,
    pub at_checkpoint: bool,
    pub model_changed: bool,
}

/// What `apply` did; `Pause` asks the call site to end the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryOutcome {
    Nothing,
    Scheduled,
    Compacted,
    Pause(PauseReason),
}

/// The action for `i`: hard threshold first, then a scheduled cut at a boundary, then scheduling.
pub fn decide(_i: &BoundaryInput) -> BoundaryAction {
    unimplemented!()
}

/// Decides for the agent's context use and rewrites its history from the log when told to.
pub async fn apply(_cx: BoundaryCx<'_>) -> BoundaryOutcome {
    BoundaryOutcome::Nothing
}
