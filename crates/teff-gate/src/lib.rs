//! The gate: evidence cards, deterministic checks, scoring, difficulty and routing. It
//! decides whether a task is ready to dispatch and which role handles it.

pub mod ask;
pub mod card;
pub mod checks;
pub mod evidence;
pub mod judge;
pub mod labels;
pub mod plan;
pub mod protocol;
pub mod result;
pub mod score;
pub mod templates;

pub use checks::{action_gate, plan_gate, review_gate};
pub use result::*;
pub use score::{Attempt, GateConfig, behaviour};
