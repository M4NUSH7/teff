//! Grouping the tool calls of one reply into ranges that may run together.

use std::ops::Range;

// [SOT:kernel:parallel-reads] Consecutive ranges over every call: read-only runs cut at `cap`, every other call alone.
pub fn groups(read_only: &[bool], cap: usize) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (i, &read) in read_only.iter().enumerate() {
        match ranges.last_mut() {
            Some(last) if read && read_only[last.start] && last.len() < cap => last.end = i + 1,
            _ => ranges.push(i..i + 1),
        }
    }
    ranges
}
