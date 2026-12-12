//! The sixteen workflow keys that moved or went away: how a load refuses them and how a file is rewritten.

use std::path::Path;

use super::ConfigError;

/// One removed key: where it was, where it went (if anywhere) and one line on what to do instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removed {
    /// The key as `workflow.toml` knew it; a `*` segment is one name (an agent type).
    pub key: &'static str,
    /// The registry key that replaces it; `None` when nothing does.
    pub to: Option<&'static str>,
    /// What to do instead; empty when `to` says it all.
    pub note: &'static str,
}

/// A key `rewrite` moved, or kept where the target already had a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// The concrete old key (`workflow.cache.anthropic.ttl`).
    pub from: String,
    /// The key it went to, or already held a value at.
    pub to: String,
}

/// A key `rewrite` removed with no replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The concrete old key (`workflow.deviation.stop_after`).
    pub key: String,
    /// The note of its `TABLE` entry.
    pub note: String,
}

/// The result of `rewrite`: both new texts and what happened to each removed key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub workflow: String,
    pub config: String,
    pub moved: Vec<Moved>,
    pub dropped: Vec<Dropped>,
    /// Keys whose target already held a value: the existing value stays.
    pub kept: Vec<Moved>,
}

const DEVIATION: &str = "set deviation in the agent file";
const CACHE: &str = "the value now applies to every agent type";

// [SOT:config:removed-keys] `TABLE`, `check`, `rewrite`: the sixteen removed keys and what refuses or rewrites them.
pub const TABLE: &[Removed] = &[
    Removed { key: "workflow.output_style", to: Some("general.output_style"), note: "" },
    Removed { key: "workflow.budget.on_limit", to: None, note: "the run pauses at the limit" },
    Removed { key: "workflow.hooks.event", to: Some("hooks.event"), note: "" },
    Removed { key: "workflow.hooks.match", to: Some("hooks.match"), note: "" },
    Removed { key: "workflow.hooks.run", to: Some("hooks.run"), note: "" },
    Removed { key: "workflow.hooks.timeout_ms", to: Some("hooks.timeout_ms"), note: "" },
    Removed { key: "workflow.hooks.fail_closed", to: Some("hooks.fail_closed"), note: "" },
    Removed { key: "workflow.cache.*.enabled", to: Some("cache.enabled"), note: CACHE },
    Removed { key: "workflow.cache.*.ttl", to: Some("cache.ttl"), note: CACHE },
    Removed { key: "workflow.cache.*.breakpoints", to: Some("cache.breakpoints"), note: CACHE },
    Removed { key: "workflow.cache.*.min_prefix_tokens", to: Some("cache.min_prefix_tokens"), note: CACHE },
    Removed { key: "workflow.subagents.max", to: Some("subagents.max"), note: "" },
    Removed { key: "workflow.deviation.require_reason", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.on_unapproved", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.stop_after", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.main_contract", to: None, note: DEVIATION },
];

// [SOT:config:removed-enforced] Whether a load refuses the removed keys; off until the last reader of one is gone.
pub const ENFORCED: bool = false;

/// The entry for a concrete key (`*` matches one segment), if it is one of the sixteen.
pub fn find(_key: &str) -> Option<&'static Removed> {
    unimplemented!("46-07a: removed::find")
}

/// `Ok` when `enforce` is false; else the first removed key of the file `text` is refused with its position.
pub fn check(_file: &Path, _text: &str, _enforce: bool) -> Result<(), ConfigError> {
    unimplemented!("46-07a: removed::check")
}

/// Both files with every removed key moved, dropped or kept, comments and order intact.
pub fn rewrite(_workflow: &str, _config: &str) -> Result<Rewrite, String> {
    unimplemented!("46-07a: removed::rewrite")
}
