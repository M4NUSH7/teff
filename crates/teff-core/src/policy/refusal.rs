//! The four overridable refusals: how one is described and how the override gate settles them.

use std::path::Path;

use crate::overrides::{OverrideGate, Refused, Resolution, RuleId};
use crate::protocol::Role;
use crate::tool::Action;

use super::paths;

pub(super) fn refused(a: &Action, root: &Path, rule: RuleId, detail: String) -> Refused {
    Refused {
        rule,
        action: a.display.clone(),
        command: a.command.clone(),
        paths: a
            .paths
            .iter()
            .map(|p| paths::rel_path(p, root).unwrap_or_else(|| p.display().to_string()))
            .collect(),
        detail,
    }
}

pub(super) enum Settled {
    Proceed,
    Ask(String),
    Deny(String),
}

pub(super) async fn settle(
    gate: Option<&OverrideGate>,
    refusals: Vec<Refused>,
    role: Role,
    session: Option<&str>,
) -> Settled {
    let Some(first) = refusals.first() else {
        return Settled::Proceed;
    };
    let Some(gate) = gate else {
        return Settled::Deny(first.detail.clone());
    };
    let mut ask: Option<String> = None;
    let mut refuse: Option<String> = None;
    for r in &refusals {
        match gate.resolve(r, role, session).await {
            Resolution::Granted { .. } => {}
            Resolution::Ask { reason } => {
                ask.get_or_insert(reason);
            }
            Resolution::Refuse { reason } => {
                refuse.get_or_insert(reason);
            }
        }
    }
    match (refuse, ask) {
        (Some(reason), _) => Settled::Deny(reason),
        (None, Some(reason)) => Settled::Ask(reason),
        (None, None) => Settled::Proceed,
    }
}
