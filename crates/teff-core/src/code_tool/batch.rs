//! Several operations in one `code` call, run at the same time.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::watch;

use crate::index::CodeIndex;
use crate::tools::SearchFilter;

use super::{Op, args, ops, pattern};

/// The most operations one `code` call takes.
pub(crate) const MAX_OPS: usize = 8;

/// One operation of a batch: its arguments and, once run, its answer or its failure.
pub(crate) struct Item {
    pub args: Value,
    pub answer: Result<String, String>,
}

/// An item and the blocking task that runs it.
type Task = (Value, tokio::task::JoinHandle<Result<String, String>>);

// [SOT:nav:code-batch] Runs every item at the same time and returns the answers in the order asked.
pub(crate) async fn run(
    index: Option<Arc<CodeIndex>>,
    items: Vec<Value>,
    filters: &[Arc<dyn SearchFilter>],
    root: &Path,
    cancel: &watch::Receiver<bool>,
) -> Vec<Item> {
    let mut tasks: Vec<Task> = Vec::with_capacity(items.len());
    for item in items {
        let index = index.clone();
        let filters = filters.to_vec();
        let root = root.to_path_buf();
        let cancel = (*cancel).clone();
        let args = item.clone();
        let handle = tokio::task::spawn_blocking(move || {
            one(index.as_ref(), &args, &filters, &root, &cancel)
        });
        tasks.push((item, handle));
    }
    let mut done = Vec::with_capacity(tasks.len());
    for (item, handle) in tasks {
        let answer = handle
            .await
            .unwrap_or_else(|e| Err(format!("code failed: {e}")));
        done.push(Item { args: item, answer });
    }
    done
}

fn one(
    index: Option<&Arc<CodeIndex>>,
    item: &Value,
    filters: &[Arc<dyn SearchFilter>],
    root: &Path,
    cancel: &watch::Receiver<bool>,
) -> Result<String, String> {
    if item.get("ops").is_some() {
        return Err("`ops` cannot be nested".into());
    }
    let a = args(item)?;
    if let Some(p) = a.pattern {
        let index = index.map(|i| &**i);
        return pattern::run_with_cancel(&p, root, index, || *cancel.borrow()).map(|o| o.text);
    }
    let Some(index) = index else {
        return Err("code index unavailable".into());
    };
    match a.op {
        Op::Map => ops::map(index, a.path, a.budget, filters),
        Op::Find => ops::find(index, a.query.unwrap_or(""), a.limit, filters),
        Op::Show => ops::show(index, a.id.unwrap_or("")),
        Op::Callers => ops::callers(index, a.id.unwrap_or("")),
        Op::Callees => ops::callees(index, a.id.unwrap_or("")),
        Op::Pattern => unreachable!("pattern handled above"),
    }
}