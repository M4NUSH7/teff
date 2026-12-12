//! The decisions switch of the first settings view: what Enter on the decisions row does.

use crate::engine::CommandCx;
use crate::judge_transport::Source;

/// One consent question the switch asks before it turns decisions on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAsk {
    pub source: Source,
    /// The consent text the person answers yes or no to.
    pub text: String,
}

/// What the switch did: a value to write, questions to ask first, or nothing but a line to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toggle {
    Set(String),
    Ask(Vec<SourceAsk>),
    Unchanged(String),
}

// [SOT:settings:decisions-consent] `toggle` flips `judge.mode` for the first view; the shell changes and writes nothing.
pub fn toggle(_cx: &CommandCx<'_>, _current: &str) -> Toggle {
    Toggle::Unchanged("decisions switch: not changed here".into())
}
