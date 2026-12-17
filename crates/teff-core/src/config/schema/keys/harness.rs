//! `harness` keys.

use super::super::Key;
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    [
        ("harness.rtk", "Rewrite shell commands to reduce output"),
        ("harness.rtk_update", "Check once a day for a newer RTK and install it"),
        ("harness.cut", "Shape long tool and shell output within hard caps"),
        ("harness.read_trim", "Outline and point to unchanged file reads"),
        ("harness.search_shape", "Collapse search results"),
        ("harness.stubs", "Replace stale tool results with blob references"),
        ("harness.compaction", "Compact history before rotating the session"),
        ("harness.memory_inject", "Retrieve memories into the turn context"),
        ("harness.prompt.output_rules", "Include output style rules in the system prompt"),
        ("harness.prompt.instructions", "Include project and global instruction files"),
        ("harness.prompt.sot", "Include source-of-truth vocabulary"),
        ("harness.prompt.skills_index", "Include the enabled skill index"),
        ("harness.prompt.memory", "Include retrieved memories in the prompt"),
        ("harness.prompt.turn_state", "Include agent and clock turn state"),
    ]
    .into_iter()
    .map(|(path, doc)| Key::config(path, ValueKind::Bool, doc).d_bool(true))
    .collect()
}
