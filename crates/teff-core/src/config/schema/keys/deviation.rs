//! `deviation` has no workflow-wide keys: per-agent `deviation` tables live in agent files and preset agent entries, not in the registry.

use super::super::Key;

pub fn rows() -> Vec<Key> {
    Vec::new()
}
