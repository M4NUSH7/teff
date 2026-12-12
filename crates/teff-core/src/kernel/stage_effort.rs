//! The effort of a stage: the role the stage speaks as, that role's effort now and the next level up.

use teff_provider::Effort;

use super::types::Stage;
use crate::engine::Turn;
use crate::models::Models;
use crate::protocol::Role;

/// The role a stage speaks as; `None` for a stage that makes no model call.
// [SOT:kernel:stage-effort] `role_of`, `for_stage` and `raise` map a stage to its role's effort and one level up.
pub fn role_of(_stage: Stage) -> Option<Role> {
    unimplemented!("46-04b: stage_effort::role_of")
}

/// The effort the stage's role runs at now, so a `/model` choice of the session wins over the settings.
pub fn for_stage(_models: &dyn Models, _stage: Stage) -> Option<Effort> {
    unimplemented!("46-04b: stage_effort::for_stage")
}

/// The next level up (none, low, medium, high); `None` when `level` is already high.
pub fn raise(_level: Option<Effort>) -> Option<Effort> {
    unimplemented!("46-04b: stage_effort::raise")
}

/// Sets the stage role's effort at the start of a stage, only when `workflow.kernel.enabled` is true.
pub fn apply(_t: &Turn<'_>, _stage: Stage) {}
