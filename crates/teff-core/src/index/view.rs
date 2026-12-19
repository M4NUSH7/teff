//! A view: the files of one checkout, as paths and blob ids.

use super::{CodeIndex, Result};

/// What one reconcile did: blobs parsed, blobs served from `facts`, per-view rows replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewCounts {
    pub parsed: usize,
    pub reused: usize,
    pub replaced: usize,
}

// [SOT:index:view] Brings the session's view to the files of its checkout.
pub fn reconcile(index: &CodeIndex) -> Result<ViewCounts> {
    let counts = refresh(index)?;
    if let Some(memory) = index.memory() {
        crate::memory::stale::check(memory, index.db(), index.root());
    }
    Ok(counts)
}

fn refresh(_index: &CodeIndex) -> Result<ViewCounts> {
    unimplemented!("54-14: reconcile a view")
}

/// Told after a checkout or a merge; `true` when the view's head or branch had changed.
pub fn head_moved(_index: &CodeIndex) -> Result<bool> {
    Ok(false)
}
