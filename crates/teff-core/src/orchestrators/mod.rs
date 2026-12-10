//! Orchestrator sessions of one run (05-workflow/04): the host that keeps several of them,
//! `/handoff-next`, verification, switching, expiry and `/orchestrator-kill`. `engine::run`
//! drives the [`Host`]; one slot behaves as the single session did before.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub(crate) mod host;
mod verify;

pub(crate) use host::{Host, SlotIo};

/// The host's clock and expiry period. A wiring slot (`EngineBuilder::put`) replaces the system
/// clock and the one-minute check, for tests.
pub struct Clock {
    pub now: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    pub every: Duration,
}

impl Default for Clock {
    fn default() -> Self {
        Clock { now: Arc::new(SystemTime::now), every: Duration::from_secs(60) }
    }
}
