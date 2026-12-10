//! Agent mailbox types: what a message is, who decided it, and the form the front end sees.

use serde::{Deserialize, Serialize};

use super::{AgentId, TaskId};

macro_rules! text_enum {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $text:literal),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),*
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),*];

            /// The stored and displayed name.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),*
                }
            }

            pub fn parse(s: &str) -> Option<Self> {
                match s {
                    $($text => Some($name::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

text_enum! {
    /// What a message is for.
    MessageKind {
        Question => "question",
        Deviation => "deviation",
        Progress => "progress",
        NeedsOverride => "needs_override",
        Redirect => "redirect",
        Stop => "stop",
    }
}

text_enum! {
    MessageStatus {
        Open => "open",
        Answered => "answered",
        Expired => "expired",
        Cancelled => "cancelled",
    }
}

text_enum! {
    /// How a message was settled.
    Decision {
        Answer => "answer",
        Approve => "approve",
        Deny => "deny",
        Adjust => "adjust",
    }
}

text_enum! {
    /// Who settled it.
    DecidedBy {
        Judge => "judge",
        Orchestrator => "orchestrator",
        User => "user",
        Default => "default",
    }
}

/// One message as a front end sees it; the body and detail stay in the database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageInfo {
    pub id: i64,
    pub from: AgentId,
    /// `orchestrator` or an agent id.
    pub to: String,
    pub kind: MessageKind,
    pub task: Option<TaskId>,
    pub subject: String,
    pub blocking: bool,
    pub status: MessageStatus,
    pub decision: Option<Decision>,
    pub decided_by: Option<DecidedBy>,
    pub default_applied: bool,
    pub due_ms: Option<i64>,
}
