//! `general`, `subagents` and `orchestrators` keys of `config.toml`.

use super::super::{Key, Strict};
use crate::config::rules::{ORCHESTRATOR_TTL, STYLES, SUBAGENTS, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("general.output_style", STYLES, "How terse the replies are").d_text("efficient"),
        Key::config("general.update_check", ValueKind::Bool, "Check for a newer release at start").d_bool(true),
        Key::config("general.clear_on_start", ValueKind::Bool, "Clear the screen before the welcome box").d_bool(true),
        Key::config("general.clear_scrollback", ValueKind::Bool, "Also erase the scrollback at launch; false keeps the earlier history").d_bool(true),
        Key::config("general.resize_settle_ms", ValueKind::Int { min: 0, max: 2000 }, "Milliseconds the size must be still before one redraw; 0 redraws at once").d_int(400),
        Key::config("general.screen", ValueKind::Choice(&["full", "inline"]), "Which screen the session runs on: full frame or inline").d_text("full"),
        Key::config("index.enabled", ValueKind::Bool, "Build the code index (symbols and call graph) for the project").d_bool(true),
        Key::config("index.max_files", ValueKind::Int { min: 0, max: 1_000_000 }, "A folder without git above this many files is not indexed; 0 = no limit").d_int(20_000),
        Key::config("index.nav_tools", ValueKind::Bool, "Several operations in one code call, and reading a symbol by name").d_bool(false),
        Key::config("index.candidates", ValueKind::Int { min: 0, max: 10 }, "Most candidate files listed at the start of a request; 0 lists none").d_int(0),
        Key::config("index.exclude", ValueKind::Text, "Extra globs the code index skips; a leading ! brings back a default exclusion").with_range("string[]").d_list(&[]),
        Key::config("index.languages", ValueKind::Text, "Languages the code index covers; empty covers every supported language").with_range("string[]").d_list(&[]),
        Key::config("index.when", ValueKind::Choice(&["start", "touch"]), "When the code index is built: at session start, or on the first file the model uses").d_text("start"),
        Key::config("index.typed_ids", ValueKind::Bool, "Print symbol ids with a sym: prefix").d_bool(false),
        Key::config("index.history.on", ValueKind::Text, "Events that start reading the commit history; empty never reads it").with_range("string[]").d_list(&["start", "commit", "merge", "checkout", "push", "idle"]),
        Key::config("history.reasons.model", ValueKind::Choice(&["decision", "off"]), "Who explains a commit with no recorded reason: the decision model, or off").d_text("decision"),
        Key::config("history.reasons.backfill", ValueKind::Bool, "Also explain commits made before asking started").d_bool(false),
        Key::config("history.reasons.backfill_tokens", ValueKind::Int { min: 0, max: 10_000_000 }, "Most tokens spent explaining those older commits").d_int(20_000),
        Key::config("subagents.max", SUBAGENTS, "Most subagents running at once").d_int(3).locked(Strict::Lower),
        Key::config("orchestrators.ttl", ORCHESTRATOR_TTL, "How long a stopped orchestrator session stays reachable").d_text("30m").locked(Strict::Lower),
    ]
}
