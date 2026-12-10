//! The sessions whose next turn skips the needs-a-plan question (`/direct`).

use std::collections::HashSet;
use std::sync::Mutex;

use crate::protocol::SessionId;

// [SOT:direct:turn] sessions marked by /direct, consumed by the next needs_plan
#[derive(Default)]
pub struct DirectTurns(Mutex<HashSet<String>>);

impl DirectTurns {
    pub fn mark(&self, s: &SessionId) {
        self.set().insert(s.0.clone());
    }

    /// True once per `mark`.
    pub fn take(&self, s: &SessionId) -> bool {
        self.set().remove(&s.0)
    }

    fn set(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}
