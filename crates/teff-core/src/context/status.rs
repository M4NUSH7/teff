//! The one-line turn status the orchestrator sees in the uncached tail: mode, size, milestone, budget, what is blocked.

use crate::protocol::{PermissionMode, SessionId};

/// What the status line is made of; a part that is `None` or empty is left out of the line.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusFacts {
    pub mode: PermissionMode,
    pub size: Option<String>,
    /// The 1-based index of the current milestone and how many there are.
    pub milestone: Option<(u32, u32)>,
    pub budget_used_usd: Option<f64>,
    pub budget_limit_usd: Option<f64>,
    pub blocked: Vec<String>,
}

/// The facts a registered source knows beyond the mode and the budget.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusParts {
    pub size: Option<String>,
    pub milestone: Option<(u32, u32)>,
    pub blocked: Vec<String>,
}

/// Supplies size, milestone and extra blocked entries at render time.
pub trait StatusSource: Send + Sync {
    fn facts(&self, session: &SessionId) -> StatusParts;
}

// [SOT:help:status] `status: ` and the known parts joined by ` | `, in a fixed order.
pub fn line(facts: &StatusFacts) -> String {
    let _ = facts;
    unimplemented!("45-15b: line")
}
