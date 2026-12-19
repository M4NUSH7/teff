//! Answers from the code graph: paths, effects, cards, topics and hubs.

use crate::index::CodeIndex;

// [SOT:code:graph-verbs] The shortest chain of edges from one thing to another.
pub(super) fn path(_index: &CodeIndex, _from: &str, _to: &str) -> Result<String, String> {
    unimplemented!("54-16: path")
}

// [SOT:code:affected] What reaches one thing backwards, then the tests to run.
pub(super) fn affected(_index: &CodeIndex, _thing: &str) -> Result<String, String> {
    unimplemented!("54-16: affected")
}

pub(super) fn explain(_index: &CodeIndex, _symbol: &str) -> Result<String, String> {
    unimplemented!("54-16: explain")
}

pub(super) fn file(_index: &CodeIndex, _path: &str) -> Result<String, String> {
    unimplemented!("54-16: file")
}

pub(super) fn query(_index: &CodeIndex, _topic: &str, _budget: Option<usize>) -> Result<String, String> {
    unimplemented!("54-16: query")
}

/// `by` is `in`, `out` or `total`.
pub(super) fn hubs(_index: &CodeIndex, _by: &str) -> Result<String, String> {
    unimplemented!("54-16: hubs")
}
