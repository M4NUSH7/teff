//! `waves` keys: the wave engine of a plan with enough tasks.

use super::super::Key;
use crate::config::rules::ValueKind;

const ENFORCE_LEVELS: ValueKind = ValueKind::Choice(&["off", "warn", "block"]);

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.waves.enabled", ValueKind::Bool, "Run a plan with enough tasks as ordered waves").d_bool(false),
        Key::workflow("workflow.waves.min_tasks", ValueKind::Int { min: 1, max: 1000 }, "Fewest plan tasks that run in waves; a smaller plan runs task by task").d_int(4),
        Key::workflow("workflow.waves.min_units", ValueKind::Int { min: 1, max: 1000 }, "Fewest tasks a wave should hold").d_int(3),
        Key::workflow("workflow.waves.max_units", ValueKind::Int { min: 1, max: 1000 }, "Most tasks a wave holds; a larger layer splits").d_int(8),
        Key::workflow("workflow.waves.enforce", ENFORCE_LEVELS, "A wave below min_units: off ignores it, warn reports it, block refuses the plan").d_text("warn").enforced(),
        Key::workflow("workflow.waves.gate", ValueKind::Text, "Commands the wave gate runs once per wave; empty entries are skipped").with_range("template[]").as_template().d_list(&["${cfg.checks.typecheck}", "${cfg.checks.lint}"]),
        Key::workflow("workflow.waves.tests", ValueKind::Choice(&["affected", "full", "off"]), "Tests the wave gate runs after its commands").d_text("affected"),
        Key::workflow("workflow.waves.specs", ValueKind::Choice(&["write", "off"]), "Write the spec folders of each unit under specs_dir").d_text("off"),
        Key::workflow("workflow.waves.specs_dir", ValueKind::Text, "Folder of the written specs").d_text(".bld"),
        Key::workflow("workflow.waves.adr_dir", ValueKind::Text, "Folder of the decision records drafted from the plan").d_text("docs/decisions"),
    ]
}
