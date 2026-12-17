//! The Op/Event protocol: the only thing front ends and the engine exchange.
//!
//! Self-contained: depends on `serde` and `tokio` only.

mod enums;
mod event;
mod ids;
mod mail;
mod op;

#[cfg(test)]
mod tests;

pub use enums::{
    ActivityPhase, ApprovalDecision, GateVerdict, OutputStyle, PermissionMode, Role, TextKind, ToolStatus,
};
pub use event::{
    BarPart, CommandInfo, CommandKind, Control, ControlKind, ControlStop, ContextCategory, ContextReport, ContextRow, Event,
    JobId, JobInfo, JobOrigin, JobState, Menu, MenuAct, MenuEmpty, MenuKey, MenuPrompt, MenuRow, MenuSearch,
    MenuTab, OrchestratorInfo, OrchestratorState, RowMark, StatsSpan, StatsTone, StatsView, StatsViewLine,
};
pub use ids::{AgentId, CallId, RequestId, SessionId, TaskId, TurnId};
pub use mail::{DecidedBy, Decision, MessageInfo, MessageKind, MessageStatus};
pub use op::{ImageInput, Op};

use tokio::sync::mpsc::{Receiver, Sender, channel as mpsc_channel};

/// The front end's half: sends `Op`, receives `Event`.
#[derive(Debug)]
pub struct FrontEnd {
    pub ops: Sender<Op>,
    pub events: Receiver<Event>,
}

/// The engine's half: receives `Op`, sends `Event`.
#[derive(Debug)]
pub struct Engine {
    pub ops: Receiver<Op>,
    pub events: Sender<Event>,
}

/// A connected pair of bounded channels, each holding up to `capacity` messages.
pub fn channel(capacity: usize) -> (FrontEnd, Engine) {
    let (op_tx, op_rx) = mpsc_channel(capacity);
    let (event_tx, event_rx) = mpsc_channel(capacity);
    (
        FrontEnd {
            ops: op_tx,
            events: event_rx,
        },
        Engine {
            ops: op_rx,
            events: event_tx,
        },
    )
}
