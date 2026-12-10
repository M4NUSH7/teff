//! Learned approvals as the class table sees them.

use crate::learned::{LearnedStore, signature_of};
use crate::tool::Action;

use super::classify::PathCx;
use super::parse::ShellKind;
use super::rules::Rule;

pub(super) fn learned_hit(store: &LearnedStore, a: &Action, tool: &str, shell: ShellKind, cx: &PathCx<'_>) -> bool {
    signature_of(a, tool, shell, cx).is_some_and(|sig| store.lookup(&sig).is_some())
}

/// The shipped `shell(*)`, `write(*)` and `edit(*)` entries are defaults, not decisions.
pub(super) fn bare_star(rule: &Rule) -> bool {
    rule.pattern.trim() == "*"
}
