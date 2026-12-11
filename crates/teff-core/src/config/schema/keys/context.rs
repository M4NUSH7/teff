//! `context` keys of `config.toml`.

use super::super::Key;
use crate::config::rules::{RATIO, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("context.compact_at", RATIO, "Share of the context window at which history is compacted").d_float(0.6),
        Key::config("context.compact_hard", RATIO, "Share of the context window at which the kernel compacts hard from the log").d_float(0.90),
        Key::config("context.memory_budget", ValueKind::Int { min: 0, max: 100_000 }, "Tokens of memory injected per turn").d_int(1500),
        Key::config("context.shell_output_max", ValueKind::Int { min: 200, max: 1_000_000 }, "Characters of shell output kept; the rest goes to blobs").d_int(4000),
        Key::config("context.stub_after_turns", ValueKind::Int { min: 2, max: 100 }, "Turns after which a long tool result is stubbed by rule").d_int(10),
    ]
}
