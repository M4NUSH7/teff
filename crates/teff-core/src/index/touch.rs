//! Index on first touch: one file indexed when the model first uses it, the rest filled in while the engine is idle.

use super::{CodeIndex, Result};

impl CodeIndex {
    // [SOT:nav:touch] Indexes `rel` now when it is admitted and not current; whether it did.
    pub fn touch(&self, _rel: &str) -> Result<bool> {
        Ok(false)
    }
}
