//! The four overridable refusals: how one is described and how the override gate settles them.

use std::path::Path;

use crate::overrides::{OverrideGate, Refused, Resolution, RuleId};
use crate::protocol::Role;
use crate::tool::Action;

use super::classify::{Class, PathCx, classify_segment, git_destructive_label};
use super::parse::ShellKind;
use super::paths;
use super::seen::{self, Seen};
use crate::tool::ActionKind;

/// The longest part of a hidden command the question repeats.
const CLIP: usize = 80;

/// The segment of either command whose class is `class`, in the order they run.
fn culprit(class: &Class, a: &Action, shell: ShellKind, cx: &PathCx<'_>) -> Option<Seen> {
    [a.command.as_deref(), a.source_command.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(|cmd| seen::entries(cmd, shell, true).ok())
        .flatten()
        .find(|e| classify_segment(&e.seg, cx).contains(class))
}

// The one table of plain reasons: a phrase per class; a wrapper that hides the command adds the real one.
pub(super) fn ask_phrase(class: &Class, a: &Action, shell: ShellKind, cx: &PathCx<'_>) -> String {
    let hit = culprit(class, a, shell, cx);
    let program = hit.as_ref().map(|e| e.seg.program.to_ascii_lowercase()).unwrap_or_default();
    let phrase = match class {
        Class::ReadIn => "reads in this project",
        Class::ReadOut => "reads outside this project",
        Class::WriteIn => "writes in this project",
        Class::WriteOut => "writes outside this project",
        Class::ShellSafe => "runs a command",
        Class::DeleteIn if program == "git" => "throws away changes",
        Class::DeleteIn => "deletes files",
        Class::DeleteOut => "deletes files outside this project",
        Class::GitDestructive => match &hit {
            Some(e) if git_destructive_label(&e.seg.raw, shell) == "branch deletion" => "deletes a branch",
            _ => "throws away changes",
        },
        Class::External => match program.as_str() {
            "git" => "sends commits to the server",
            "cargo" | "npm" | "pnpm" | "yarn" | "twine" => "publishes a package",
            _ => "reaches the network",
        },
        Class::Mcp { .. } => "calls an outside tool",
        Class::Unknown if a.kind == ActionKind::Shell => "teff does not know this command",
        Class::Unknown => "teff does not know this action",
    };
    match hit {
        Some(e) if !e.via.is_empty() => {
            let real: String = e.seg.raw.chars().take(CLIP).collect();
            let more = if e.seg.raw.chars().count() > CLIP { "..." } else { "" };
            format!("{phrase}: {real}{more}")
        }
        _ => phrase.to_string(),
    }
}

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
