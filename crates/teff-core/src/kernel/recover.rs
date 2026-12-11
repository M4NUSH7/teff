//! Recovery from a context-too-long reply: one rebuild from the log with a harder cut, then a pause.

use std::sync::Arc;

use teff_provider::fallback::ModelKey;

use crate::context::Context;
use crate::engine::{Shared, TurnIo};
use crate::protocol::SessionId;

/// What the call site does after an overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Retry,
    Pause,
}

/// What `on_overflow` needs; the context is the agent's own.
pub struct RecoverCx<'a> {
    pub shared: &'a Arc<Shared>,
    pub context: &'a mut Context,
    pub session: &'a SessionId,
    pub io: &'a TurnIo,
    pub turn: u32,
    pub key: &'a ModelKey,
    /// The token estimate of the request that overflowed.
    pub sent_tokens: u64,
}

/// The overflow count of the current episode; an agent holds one.
#[derive(Debug, Default)]
pub struct Recover {
    pub attempts: u32,
}

impl Recover {
    /// The first overflow since the last success rebuilds the history and retries; the second pauses.
    pub async fn on_overflow(&mut self, _cx: RecoverCx<'_>) -> Recovery {
        unimplemented!()
    }

    /// A reply arrived: the next overflow starts a new episode.
    pub fn on_success(&mut self) {}
}
