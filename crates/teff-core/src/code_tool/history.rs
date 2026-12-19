//! Answers from the commit history: the changes of one thing and the hunks of one change.

use crate::index::CodeIndex;

// [SOT:code:history-verb] Every change of a file or a symbol, newest first; `before` pages to older ones.
pub(super) fn history(_index: &CodeIndex, _thing: &str, _before: Option<&str>) -> Result<String, String> {
    unimplemented!("54-19: history")
}

// [SOT:code:diff-verb] The hunks of one file in one commit, or its uncommitted change.
pub(super) fn diff(_index: &CodeIndex, _path: &str, _commit: Option<&str>, _from_line: Option<usize>) -> Result<String, String> {
    unimplemented!("54-19: diff")
}
