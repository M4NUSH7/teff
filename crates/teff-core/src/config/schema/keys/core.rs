//! `core` keys: the version, preset, policy, merge and vars tables of `workflow.toml`.

use super::super::Key;
use crate::config::rules::ValueKind;

const PRESETS: ValueKind = ValueKind::Choice(&["classic", "standard", "solo", "strict", "docs"]);
const ENFORCE: ValueKind = ValueKind::Choice(&["off", "warn", "block"]);

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.version", ValueKind::Int { min: 1, max: 2 }, "File format: 1 is read only from workflow.json, above 2 is refused").d_int(1),
        Key::workflow("workflow.preset", PRESETS, "Built-in preset under the files; the highest layer that sets it wins").d_text("classic"),
        Key::workflow("workflow.policy.default_enforce", ENFORCE, "Enforcement for rules that do not set one").d_text("warn").enforced(),
        Key::workflow("workflow.policy.lock", ValueKind::Text, "Keys a project or session may only tighten; read from the global file only").with_range("string[]").d_list(&[]),
        Key::workflow("workflow.merge.append", ValueKind::Text, "Dotted array keys whose values in this file are appended to the lower result").with_range("string[]").d_list(&[]),
        Key::workflow("workflow.merge.remove", ValueKind::Text, "Table of dotted array key to the values removed from the lower result").with_range("table"),
        Key::workflow("workflow.merge.replace", ValueKind::Text, "Dotted table keys this file replaces instead of merging").with_range("string[]").d_list(&[]),
        Key::workflow("workflow.vars.*", ValueKind::Text, "User variable, used as ${vars.<name>}; the value is a template").as_template(),
    ]
}
