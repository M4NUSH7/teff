//! `workflow.stage.*` keys: one row per field of a `[[stage]]` entry in a workflow file.

use super::super::Key;
use crate::config::rules::ValueKind;

const AFTER: ValueKind = ValueKind::Choice(&["plan", "work", "check", "verify"]);
const SIZES: ValueKind = ValueKind::Choice(&["small", "medium", "large"]);
const GATE: ValueKind = ValueKind::Choice(&["block", "advise"]);
const ROUNDS: ValueKind = ValueKind::Int { min: 1, max: 10 };
const TIMEOUT: ValueKind = ValueKind::DurationMs { min: 1000, max: 3_600_000 };

// [SOT:cfg:schema] The eight `[[stage]]` rows; all trusted because a stage runs commands.
pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.stage.id", ValueKind::Text, "Name of the extra stage").trusted(),
        Key::workflow("workflow.stage.after", AFTER, "Built-in point the stage follows").trusted(),
        Key::workflow("workflow.stage.run", ValueKind::Text, "Command the stage runs").trusted(),
        Key::workflow("workflow.stage.agent", ValueKind::Text, "Agent the stage starts instead of a command").trusted(),
        Key::workflow("workflow.stage.sizes", SIZES, "Run sizes the stage applies to; empty means all").trusted(),
        Key::workflow("workflow.stage.gate", GATE, "Whether a failing stage blocks the run or only advises").d_text("block").trusted(),
        Key::workflow("workflow.stage.max_rounds", ROUNDS, "Rounds a failing blocking stage gets").d_int(3).trusted(),
        Key::workflow("workflow.stage.timeout", TIMEOUT, "Time a stage command may take").d_text("10m").trusted(),
    ]
}
