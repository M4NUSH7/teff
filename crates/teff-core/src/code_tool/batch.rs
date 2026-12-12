//! Several operations in one `code` call, run at the same time.

use std::sync::Arc;

use serde_json::Value;

use crate::index::CodeIndex;

/// One operation of a batch: its arguments and, once run, its answer or its failure.
#[allow(dead_code)] // used once `run` is wired into `CodeTool::call`
pub(crate) struct Item {
    pub args: Value,
    pub answer: Result<String, String>,
}

// [SOT:nav:code-batch] Runs every item at the same time and returns the answers in the order asked.
#[allow(dead_code)] // used once `run` is wired into `CodeTool::call`
pub(crate) fn run(_index: &Arc<CodeIndex>, _items: Vec<Value>) -> Vec<Item> {
    unimplemented!()
}
