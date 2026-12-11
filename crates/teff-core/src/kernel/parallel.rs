//! Grouping the tool calls of one reply into ranges that may run together.

use std::ops::Range;

/// Consecutive ranges over every call: read-only runs cut at `cap`, every other call alone.
pub fn groups(_read_only: &[bool], _cap: usize) -> Vec<Range<usize>> {
    unimplemented!()
}
