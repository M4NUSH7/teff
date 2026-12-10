//! `plan` keys of `config.toml`: the plan gate.

use super::super::{Key, Strict};
use crate::config::rules::{RATIO, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("plan.enforce", ValueKind::Bool, "Require a plan before the first change of each turn").d_bool(true).locked(Strict::Bool(true)),
        Key::config("plan.steps_at", RATIO, "Rule score from which numbered steps are required").d_float(0.12).locked(Strict::Lower),
        Key::config("plan.judge_wait_ms", ValueKind::Int { min: 0, max: 10_000 }, "Milliseconds the depth question may take; 0 selects the rule alone").d_int(1500),
        Key::config("plan.roles.orchestrator", ValueKind::Bool, "The orchestrator plans first").d_bool(true).locked(Strict::Bool(true)),
        Key::config("plan.roles.implementor", ValueKind::Bool, "The implementor plans first").d_bool(true).locked(Strict::Bool(true)),
        Key::config("plan.roles.worker", ValueKind::Bool, "The worker plans first").d_bool(true).locked(Strict::Bool(true)),
        Key::config("plan.roles.reviewer", ValueKind::Bool, "The reviewer plans first").d_bool(false).locked(Strict::Bool(true)),
        Key::config("plan.roles.utility", ValueKind::Bool, "The utility agent plans first").d_bool(false).locked(Strict::Bool(true)),
    ]
}
