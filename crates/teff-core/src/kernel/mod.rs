//! The run kernel: size, plan file, saved state, evidence and the stages around them.

pub mod boundary;
pub mod check;
pub mod checkpoint;
pub mod cites;
pub mod driver;
pub mod escalate;
pub mod evidence;
pub mod idle;
pub mod keepalive;
pub mod lease;
pub mod loop_guard;
pub mod milestone;
pub mod model_gate;
pub mod parallel;
pub mod plan_file;
pub mod recover;
pub mod resume;
pub mod revert;
pub mod size;
pub mod stage_effort;
pub mod state;
pub mod steer;
pub mod types;
pub mod verify;
pub mod window;

use std::sync::Arc;

use crate::engine::EngineBuilder;
use crate::session::Prepared;

/// Wiring: nothing is installed while `workflow.kernel.enabled` is false.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    if !p.settings.workflow.kernel.enabled {
        return;
    }
    b.pipeline(Arc::new(driver::KernelPipeline));
    b.put(Arc::new(keepalive::KeepSlot::default()));
}
