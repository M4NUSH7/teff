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

/// What a set of answers is for: the decisions switch, or the choice of one decision source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Mode,
    Source(Source),
}

/// Choosing `wanted` as `judge.source`: `Set(source)` when it is agreed, else `Ask` for that source first; the shell changes nothing.
pub fn pick_source(_cx: &CommandCx<'_>, _wanted: Source) -> Toggle {
    Toggle::Unchanged("decision source: not changed here".into())
}

/// The answers to `asks`: writes `judge.consent.<source> = true` to the user file for each source in `agreed`, then says what `purpose` becomes; the shell writes nothing.
pub fn answer(_cx: &CommandCx<'_>, _purpose: Purpose, _asks: &[SourceAsk], _agreed: &[Source]) -> Toggle {
    Toggle::Unchanged("decisions answer: not changed here".into())
}
