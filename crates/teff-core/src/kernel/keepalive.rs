//! A 1-token request before a short-lived prompt cache lapses, while a wait or a long tool runs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_provider::{CacheMode, CacheTtl, ChatRequest, Provider};
use tokio::sync::mpsc::Sender;

use crate::engine::Shared;
use crate::protocol::{Event, SessionId};

/// Longest cache lifetime the kernel pings for, less the margin.
pub const PING_INTERVAL: Duration = Duration::from_secs(270);
/// Pings per wait unless `workflow.kernel.keepalive_max` says otherwise.
pub const PING_MAX: u32 = 6;

/// How often and how many times to ping while one wait lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepPlan {
    pub interval: Duration,
    pub max: u32,
}

impl KeepPlan {
    /// `Some` only for an explicit cache with the 5-minute lifetime.
    pub fn for_cache(_mode: CacheMode, _ttl: CacheTtl) -> Option<KeepPlan> {
        None
    }
}

/// What `remember` keeps for the next wait.
pub struct Kept {
    pub provider: Arc<dyn Provider>,
    pub request: ChatRequest,
    pub plan: KeepPlan,
}

/// The `Shared` slot of the last request; installed only when `workflow.kernel.enabled` is true.
#[derive(Default)]
pub struct KeepSlot(pub Mutex<Option<Kept>>);

/// The request as a ping: the same bytes but for `max_output` of 1.
pub fn ping_request(_req: &ChatRequest) -> ChatRequest {
    unimplemented!()
}

/// Stores the last request, its provider and plan (or forgets them when `plan` is `None`).
pub fn remember(_shared: &Shared, _provider: &Arc<dyn Provider>, _req: &ChatRequest, _plan: Option<KeepPlan>) {}

/// Pings until dropped, each ping noted on `events`; `None` when the kernel or the keepalive is off or nothing is remembered.
pub fn watch(_shared: &Arc<Shared>, _session: &SessionId, _events: Sender<Event>) -> Option<WaitGuard> {
    None
}

/// Holds the ping task of one wait; dropping it stops the pings.
pub struct WaitGuard {
    pub task: Option<tokio::task::JoinHandle<()>>,
}
