//! What is derived from the repository's commits.

pub mod reasons;
pub mod scan;
pub mod watch;

pub use scan::{ScanReport, Want, scan};

use std::sync::Arc;
use std::thread::JoinHandle;

use crate::index::CodeIndex;

/// What the background history reader needs.
pub struct Start {
    pub index: Arc<CodeIndex>,
    /// `[index.history] on`: the events that start a read.
    pub on: Vec<String>,
    /// Run after each read that added commits; the session asks for reasons here.
    pub after_scan: Option<Arc<dyn Fn() + Send + Sync>>,
}

// [SOT:history:start] Starts the background reader, `None` when `on` is empty; it ends when the index is asked to stop.
pub fn start(_start: Start) -> Option<JoinHandle<()>> {
    None
}

// [SOT:history:view] The scanned commits the view's head reaches, newest first.
pub fn commits(_index: &CodeIndex) -> crate::index::Result<Vec<String>> {
    unimplemented!("54-18: the history of the view")
}
