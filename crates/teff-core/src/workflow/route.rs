use crate::config::WorkflowRouting;
use crate::protocol::Role;

/// Worker iff confidence is above the minimum and difficulty below the maximum, else implementor.
pub fn route(confidence: f32, difficulty: f32, r: &WorkflowRouting) -> Role {
    if confidence > r.worker_min_confidence as f32 && difficulty < r.worker_max_difficulty as f32 {
        Role::Worker
    } else {
        Role::Implementor
    }
}

/// The role as the status line and `routing_outcomes` name it.
pub(super) fn label(role: Role) -> &'static str {
    match role {
        Role::Orchestrator => "orchestrator",
        Role::Implementor => "implementor",
        Role::Worker => "worker",
        Role::Reviewer => "reviewer",
        Role::Utility => "utility",
    }
}
