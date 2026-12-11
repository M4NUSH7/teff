//! The kernel driver: the stages of a run in the order its size gives, the state saved at every boundary.

use futures_util::future::BoxFuture;

use crate::engine::{DirectPipeline, EngineError, Pipeline, Turn};

use super::boundary::{self, BoundaryCx, BoundaryOutcome};
use super::types::{CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, VerifyOutcome, WorkDone};

/// What one stage sees: the turn and the saved state of the run.
pub struct StageCx<'a, 'b> {
    pub t: &'a mut Turn<'b>,
    pub st: &'a mut KernelState,
}

/// The five stages; the driver is tested with fakes and run with `RealStages`.
pub trait Stages: Send + Sync {
    /// The milestones of the request.
    fn plan<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>>;
    /// Writes under the lease; `feedback` goes into the same context.
    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>>;
    fn check<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome>;
    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome>;
    /// Commits the milestone; `Err` is a refusal.
    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>>;
}

// [SOT:kernel:driver] Runs the stages of `start` (or a new state) by size and saves the state at every boundary.
pub async fn drive(_stages: &dyn Stages, _t: &mut Turn<'_>, _prompt: &str, _start: Option<KernelState>) -> Outcome {
    unimplemented!()
}

/// The boundary check of a checkpoint (`at_checkpoint` true), for the driver to call after each one.
pub async fn at_checkpoint(t: &mut Turn<'_>) -> BoundaryOutcome {
    let turn = t.number();
    let (agent, io) = t.split();
    boundary::apply(BoundaryCx { agent, io, turn, at_checkpoint: true, model_changed: false }).await
}

// [SOT:kernel:pipeline] The pipeline installed when `workflow.kernel.enabled` is true.
pub struct KernelPipeline;

impl Pipeline for KernelPipeline {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        DirectPipeline.turn(t, prompt)
    }
}

/// The stages over the real modules: `milestone::work`, `check::run`, `verify::run`, `revert::run`, `checkpoint::run`.
pub struct RealStages;

impl Stages for RealStages {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async move { unimplemented!() })
    }

    fn work<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move { unimplemented!() })
    }

    fn check<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move { unimplemented!() })
    }

    fn verify<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move { unimplemented!() })
    }

    fn checkpoint<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async move { unimplemented!() })
    }
}
