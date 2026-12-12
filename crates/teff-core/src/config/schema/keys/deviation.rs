//! `deviation` has no workflow-wide keys: each agent's `deviation` table is listed with the `agents` keys (ADR 0031).

use super::super::Key;

pub fn rows() -> Vec<Key> {
    Vec::new()
}
