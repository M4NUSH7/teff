//! Compaction while the user is away, before the prompt cache lapses.

use std::time::Duration;

use tokio::time::Instant;

use crate::engine::Runtime;
use crate::orchestrators::host::Host;

/// What the idle arm of the engine loop remembers between ticks.
#[derive(Debug, Default)]
pub struct IdleState {
    /// When the current idle period began.
    pub since: Option<Instant>,
    /// The turn number last seen; a new one starts a new idle period.
    pub turn: u32,
    /// Compacted in this idle period already.
    pub already: bool,
}

/// True from `ttl - 60 s` of idleness, when `enabled` (`workflow.kernel.idle_compact`), the context is used enough and nothing compacted yet.
pub fn due(_enabled: bool, _idle_for: Duration, _ttl: Duration, _used: f32, _min_use: f32, _already: bool) -> bool {
    unimplemented!()
}

/// Called every 30 s while no turn runs; compacts the current session when `due`.
pub(crate) async fn on_tick(_rt: &mut Runtime, _host: &mut Host) {}
