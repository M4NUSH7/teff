//! `deviation` keys: reasons, unapproved deviations and the main agent's contract (ADR 0031).

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.deviation.require_reason", ValueKind::Choice(&["off", "warn", "block"]), "Whether a deviation must say why; block refuses one with no reason")
            .d_text("warn")
            .enforced(),
        Key::workflow("workflow.deviation.on_unapproved", ValueKind::Choice(&["refuse", "stop", "kill"]), "What stop_after unapproved deviations lead to: refuse each, stop the agent, or kill it")
            .d_text("refuse")
            .locked(Strict::Order(&["refuse", "stop", "kill"])),
        Key::workflow("workflow.deviation.stop_after", ValueKind::Int { min: 1, max: 20 }, "Unapproved deviations before the agent is stopped or killed")
            .d_int(3)
            .locked(Strict::Lower),
        Key::workflow("workflow.deviation.main_contract", ValueKind::Bool, "Bind the main agent to the contract of the plan task it runs")
            .d_bool(false)
            .locked(Strict::Bool(true)),
    ]
}
