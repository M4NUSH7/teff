//! Permission types and the call site's contract. The policy (modes, rules, allow-always
//! storage, yolo) is `03-permissions-hooks`; [`AskWrites`] is the default until it installs.

use std::path::Path;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::hooks::HookDecision;
use crate::protocol::{ApprovalDecision, PermissionMode, Role};
use crate::tool::{Action, ActionKind, WriteSet};

pub struct PermissionRequest<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub actions: &'a [Action],
    pub role: Role,
    pub mode: PermissionMode,
    pub root: &'a Path,
    pub write_set: Option<&'a WriteSet>,
    pub hook: Option<HookDecision>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow { by: Approval },
    Ask { reason: String },
    Deny { reason: String },
}

/// Stored in `tool_calls.approval` as snake case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Rule,
    Mode,
    AllowOnce,
    AllowAlways,
}

impl Approval {
    pub fn as_str(self) -> &'static str {
        match self {
            Approval::Rule => "rule",
            Approval::Mode => "mode",
            Approval::AllowOnce => "allow_once",
            Approval::AllowAlways => "allow_always",
        }
    }
}

/// Contract every policy keeps: a hook `Deny` is `Deny`; a hook `Ask` is at least `Ask`;
/// `Action::ask` is at least `Ask`; a policy may raise caution, never lower a `Deny`.
pub trait Permissions: Send + Sync {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict>;
    /// `check` for the agent's own session, so an override matches that session's prompt.
    fn check_in<'a>(&'a self, _session: &'a str, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        self.check(req)
    }
    /// The user answered an approval prompt for these actions.
    fn observe(&self, _req: &PermissionRequest<'_>, _decision: ApprovalDecision) {}
    /// The user chose `AllowAlways`.
    fn remember(&self, req: &PermissionRequest<'_>);
    fn initial_mode(&self) -> PermissionMode;
    /// `Err`: refused, with the line to show.
    fn set_mode(&self, mode: PermissionMode) -> Result<(), String>;
    /// `Some(prompt)`: the user must approve before `set_mode` is called (yolo, first time).
    fn needs_confirm(&self, _mode: PermissionMode) -> Option<String> {
        None
    }
    /// Called once the user approved the prompt from `needs_confirm`, before `set_mode`.
    fn confirm_mode(&self, _mode: PermissionMode) {}
}

/// Default until `03-permissions-hooks` installs its policy: read-only calls are allowed by
/// the mode, every other call asks.
pub struct AskWrites;

impl Permissions for AskWrites {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        Box::pin(async move {
            if req.hook == Some(HookDecision::Deny) {
                return Verdict::Deny {
                    reason: "denied by a hook".into(),
                };
            }
            if let Some(reason) = req.actions.iter().find_map(|a| a.ask.clone()) {
                return Verdict::Ask { reason };
            }
            if req.hook == Some(HookDecision::Ask) {
                return Verdict::Ask {
                    reason: "a hook asked for approval".into(),
                };
            }
            let read_only = req
                .actions
                .iter()
                .all(|a| matches!(a.kind, ActionKind::Read | ActionKind::Search | ActionKind::Internal)
                    || (matches!(a.kind, ActionKind::Repo | ActionKind::Ci) && a.tool.as_deref() == Some("status")));
            if read_only {
                Verdict::Allow { by: Approval::Mode }
            } else {
                Verdict::Ask {
                    reason: format!("{} changes something", req.tool),
                }
            }
        })
    }

    fn remember(&self, _req: &PermissionRequest<'_>) {}

    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }

    fn set_mode(&self, mode: PermissionMode) -> Result<(), String> {
        if mode == PermissionMode::Manual {
            Ok(())
        } else {
            Err("only manual mode exists until the permission policy is installed".into())
        }
    }
}
