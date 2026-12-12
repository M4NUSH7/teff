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
    let mut parts = vec![format!("mode {}", facts.mode.as_str())];
    if let Some(size) = &facts.size {
        parts.push(format!("size {size}"));
    }
    if let Some((index, total)) = facts.milestone {
        parts.push(format!("milestone {index}/{total}"));
    }
    if let Some(used) = facts.budget_used_usd {
        match facts.budget_limit_usd {
            Some(limit) => parts.push(format!("budget ${used:.2} of ${limit:.2}")),
            None => parts.push(format!("budget ${used:.2} spent")),
        }
    }
    if !facts.blocked.is_empty() {
        parts.push(format!("blocked: {}", facts.blocked.join(", ")));
    }
    format!("status: {}", parts.join(" | "))
}
