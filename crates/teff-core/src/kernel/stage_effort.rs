//! The effort of a stage: the role the stage speaks as, that role's effort now and the next level up.

use teff_provider::Effort;

use super::types::Stage;
use crate::engine::Turn;
use crate::models::Models;
use crate::protocol::Role;

/// The role a stage speaks as; `None` for a stage that makes no model call.
// [SOT:kernel:stage-effort] `role_of`, `for_stage` and `raise` map a stage to its role's effort and one level up.
pub fn role_of(stage: Stage) -> Option<Role> {
    match stage {
        Stage::Plan => Some(Role::Orchestrator),
        Stage::Work => Some(Role::Implementor),
        Stage::Verify => Some(Role::Reviewer),
        Stage::Check | Stage::Checkpoint | Stage::Done => None,
    }
}

/// The effort the stage's role runs at now, so a `/model` choice of the session wins over the settings.
pub fn for_stage(models: &dyn Models, stage: Stage) -> Option<Effort> {
    role_of(stage).and_then(|role| models.effort(role))
}

/// The next level up (none, low, medium, high); `None` when `level` is already high.
pub fn raise(level: Option<Effort>) -> Option<Effort> {
    match level {
        None | Some(Effort::None) => Some(Effort::Low),
        Some(Effort::Low) => Some(Effort::Medium),
        Some(Effort::Medium) => Some(Effort::High),
        Some(Effort::High) => None,
    }
}

/// Sets the stage role's effort at the start of a stage, only when `workflow.kernel.enabled` is true.
pub fn apply(t: &Turn<'_>, stage: Stage) {
    if !t.settings().workflow.kernel.enabled {
        return;
    }
    if let Some(role) = role_of(stage)
        && let Some(effort) = for_stage(t.shared().models.as_ref(), stage)
    {
        let _ = t.shared().models.set_effort(role, Some(effort));
    }
}
