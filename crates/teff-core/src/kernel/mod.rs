//! The run kernel: size, plan file, saved state, evidence and the stages around them.

pub mod check;
pub mod checkpoint;
pub mod evidence;
pub mod loop_guard;
pub mod milestone;
pub mod plan_file;
pub mod revert;
pub mod size;
pub mod state;
pub mod steer;
pub mod types;
pub mod verify;
pub mod window;

use crate::engine::EngineBuilder;
use crate::session::Prepared;

/// Wiring: nothing is installed while `workflow.kernel.enabled` is false.
pub fn install(_b: &mut EngineBuilder, _p: &Prepared) {}
