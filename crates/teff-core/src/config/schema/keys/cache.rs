//! `cache` keys: prompt caching for every agent in `config.toml`, per agent type in `workflow.toml`.

use super::super::Key;
use crate::config::rules::{BREAKPOINTS, CACHE_TTL, MIN_PREFIX, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("cache.enabled", ValueKind::Bool, "Use prompt caching; unset falls through to the provider default"),
        Key::config("cache.ttl", CACHE_TTL, "How long a cached prefix lives"),
        Key::config("cache.breakpoints", BREAKPOINTS, "Where cache breakpoints are placed"),
        Key::config("cache.min_prefix_tokens", MIN_PREFIX, "Smallest prefix worth caching, in tokens"),
        Key::workflow("workflow.cache.*.enabled", ValueKind::Bool, "Use prompt caching for this agent type"),
        Key::workflow("workflow.cache.*.ttl", CACHE_TTL, "How long a cached prefix lives for this agent type"),
        Key::workflow("workflow.cache.*.breakpoints", BREAKPOINTS, "Where cache breakpoints are placed for this agent type"),
        Key::workflow("workflow.cache.*.min_prefix_tokens", MIN_PREFIX, "Smallest prefix worth caching for this agent type"),
    ]
}
