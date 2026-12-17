//! Small enums shared by `Op` and `Event`. All serialise in `snake_case`.

use serde::{Deserialize, Serialize};

/// The role an agent plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Orchestrator,
    Implementor,
    Worker,
    Reviewer,
    Utility,
}

/// How much the engine may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Manual,
    Auto,
    Yolo,
}

impl PermissionMode {
    /// The name the wire, the status bar and `/mode` use.
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Manual => "manual",
            PermissionMode::Auto => "auto",
            PermissionMode::Yolo => "yolo",
        }
    }
}

/// How much prose the engine writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStyle {
    Efficient,
    Descriptive,
}

/// The user's answer to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// What a block of text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextKind {
    Finding,
    Question,
    Error,
    Reasoning,
    /// A section title in command output; the front end draws it as a rule between groups.
    Section,
    /// The output of a user `!` command; drawn like a finding until the shell look lands.
    Shell,
    /// The output of a masked `!!` run, which the agent never sees; the front end labels it.
    ShellMasked,
}

/// What the agent is doing, for the working indicator (`Event::Activity`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityPhase {
    Thinking,
    Writing,
    Working,
    Reading,
    Editing,
    Orchestrating,
    Compacting,
    HandingOff,
    Waiting,
    Retrying,
    Paused,
    Idle,
}

/// The gate's dispatch verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    Yes,
    No,
}

/// How a tool call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Failed,
    Denied,
    Cancelled,
}
