//! `Op`: what a front end sends to the engine.

use serde::{Deserialize, Serialize};

use super::{AgentId, ApprovalDecision, Decision, JobId, OutputStyle, PermissionMode, RequestId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInput {
    pub mime: String,
    pub data: String,
    pub width: u32,
    pub height: u32,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Op {
    UserPrompt {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageInput>,
    },
    Interrupt,
    Approval {
        request: RequestId,
        decision: ApprovalDecision,
    },
    SlashCommand {
        name: String,
        /// Raw remainder of the line after the command name.
        args: String,
    },
    SetMode {
        mode: PermissionMode,
    },
    SetOutputStyle {
        style: OutputStyle,
    },
    Compact,
    Shutdown,
    MenuAction {
        menu: String,
        row: Option<String>,
        key: String,
        input: Option<String>,
    },
    /// A message to a subagent, running or finished.
    AgentPrompt {
        agent: AgentId,
        text: String,
    },
    /// Stops that subagent only.
    AgentInterrupt {
        agent: AgentId,
    },
    /// Hands the work over to a fresh orchestrator session (`/handoff-next`).
    HandoffNext {
        note: Option<String>,
    },
    /// Makes that orchestrator the current one.
    SwitchOrchestrator {
        agent: AgentId,
    },
    /// Removes that orchestrator (not the current one).
    KillOrchestrator {
        agent: AgentId,
    },
    /// Answers an open mailbox message; the first answer wins.
    AgentReply {
        id: i64,
        decision: Decision,
        text: String,
    },
    /// Turns the full screen's text screens on or off: while on, a screen command prints a menu.
    Screens {
        on: bool,
    },
    /// Stops that shell job and its children.
    JobKill {
        job: JobId,
    },
    /// Asks for the output of that job; the answer is `Event::JobOutput`.
    JobOutput {
        job: JobId,
    },
}
