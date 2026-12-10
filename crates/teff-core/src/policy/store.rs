//! Remembered allow-always rules and library mode persistence.

use std::path::Path;

use crate::tool::{Action, ActionKind};

use super::paths;

pub fn remember_rule(action: &Action, tool: &str, root: &Path) -> String {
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
