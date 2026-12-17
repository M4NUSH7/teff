//! Remembered allow-always rules and library mode persistence.

use std::path::Path;

use crate::tool::{Action, ActionKind};

use super::parse::ShellKind;
use super::paths;
use super::seen;

/// The commands of a shell action: what runs, then what the model wrote when that differs.
fn commands(action: &Action) -> Vec<&str> {
    let mut out: Vec<&str> = action.command.as_deref().into_iter().collect();
    if let Some(source) = action.source_command.as_deref()
        && !out.contains(&source)
    {
        out.push(source);
    }
    if out.is_empty() {
        out.push("");
    }
    out
}

/// A command that is one command inside wrappers is remembered as the command it runs; any other, as written.
fn shell_rule(cmd: &str) -> String {
    if let Ok(entries) = seen::entries(cmd, ShellKind::native(), false)
        && let [one] = entries.as_slice()
        && !one.via.is_empty()
        && one.seg.redir_writes.is_empty()
        && !one.seg.unknown
    {
        return format!("shell({})", one.seg.raw);
    }
    format!("shell({cmd})")
}

/// The rules that remember an action: one per command for a shell action, else one.
pub fn remember_rules(action: &Action, tool: &str, root: &Path) -> Vec<String> {
    match action.kind {
        ActionKind::Shell => commands(action).into_iter().map(shell_rule).collect(),
        _ => vec![remember_rule(action, tool, root)],
    }
}

/// Every command of the action is covered by a remembered rule, as now written or as an older version wrote it (the line itself).
pub fn remembered_by(rules: &[String], action: &Action, tool: &str, root: &Path) -> bool {
    match action.kind {
        ActionKind::Shell => commands(action)
            .into_iter()
            .all(|cmd| rules.iter().any(|r| *r == shell_rule(cmd) || *r == format!("shell({cmd})"))),
        _ => rules.iter().any(|r| *r == remember_rule(action, tool, root)),
    }
}

fn remember_rule(action: &Action, tool: &str, root: &Path) -> String {
    match action.kind {
        ActionKind::Shell => {
            let cmd = action.command.as_deref().unwrap_or("");
            format!("shell({cmd})")
        }
        ActionKind::Read | ActionKind::Search => {
            let p = action
                .paths
                .first()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            format!("read({p})")
        }
        ActionKind::Write | ActionKind::Delete => {
            let rel = action
                .paths
                .first()
                .and_then(|p| paths::rel_path(p, root))
                .unwrap_or_else(|| {
                    action
                        .paths
                        .first()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                });
            if tool.eq_ignore_ascii_case("edit") {
                format!("edit({rel})")
            } else {
                format!("write({rel})")
            }
        }
        ActionKind::Mcp => {
            let server = action.server.as_deref().unwrap_or("");
            let t = action.tool.as_deref().unwrap_or("");
            format!("mcp({server}/{t})")
        }
        ActionKind::Repo => format!("repo({})", action.tool.as_deref().unwrap_or("*")),
        ActionKind::Ci => format!("ci({})", action.tool.as_deref().unwrap_or("*")),
        ActionKind::Other | ActionKind::Internal => format!("{tool}(*)"),
    }
}

pub fn parse_mode(s: &str) -> Option<crate::protocol::PermissionMode> {
    match s {
        "manual" => Some(crate::protocol::PermissionMode::Manual),
        "auto" => Some(crate::protocol::PermissionMode::Auto),
        "yolo" => Some(crate::protocol::PermissionMode::Yolo),
        _ => None,
    }
}

pub fn mode_str(m: crate::protocol::PermissionMode) -> &'static str {
    match m {
        crate::protocol::PermissionMode::Manual => "manual",
        crate::protocol::PermissionMode::Auto => "auto",
        crate::protocol::PermissionMode::Yolo => "yolo",
    }
}
