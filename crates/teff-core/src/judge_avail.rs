//! Retry verdicts and the per-source breaker: the pure availability policy of one lane.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::judge_transport::{DecisionTransport, TransportError};

/// A 429 delay at or under this is waited out on the same lane.
pub const SHORT_RETRY: Duration = Duration::from_secs(2);
/// The longest a lane stays open for one failure.
pub const MAX_OPEN: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    RetrySame(Duration),
    Fallback { open_for: Duration, halve: bool, reason: String },
    KeyRejected,
    Split,
    Blocked,
    Malformed,
}

// [SOT:judge:classify] The A.7 trigger table: one transport error becomes one verdict.
pub fn classify(err: &TransportError, cooldown: Duration) -> Verdict {
    let _ = (err, cooldown);
    unimplemented!()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Closed,
    /// `until` is `None` while the key is rejected.
    Open { until: Option<Instant> },
    Probe,
}

#[derive(Debug, Default)]
#[allow(dead_code)]
struct LaneState {
    open_until: Option<Instant>,
    probing: bool,
    rejected_tag: Option<String>,
    reason: Option<String>,
    concurrency: usize,
}

// [SOT:judge:breaker] One transport with its breaker, its probe and its current concurrency.
#[allow(dead_code)]
pub struct Lane {
    transport: Arc<dyn DecisionTransport>,
    configured: usize,
    state: Mutex<LaneState>,
}

impl Lane {
    pub fn new(transport: Arc<dyn DecisionTransport>, concurrency: usize) -> Lane {
        let _ = (transport, concurrency);
        unimplemented!()
    }

    pub fn transport(&self) -> &Arc<dyn DecisionTransport> {
        unimplemented!()
    }

    pub fn availability(&self, now: Instant, key_tag: &str) -> Availability {
        let _ = (now, key_tag);
        unimplemented!()
    }

    /// True once per probe window: the first caller after the deadline gets the probe.
    pub fn take_probe(&self, now: Instant) -> bool {
        let _ = now;
        unimplemented!()
    }

    pub fn open(&self, now: Instant, open_for: Duration, reason: impl Into<String>) {
        let _ = (now, open_for, reason.into());
        unimplemented!()
    }

    pub fn reject_key(&self, tag: &str) {
        let _ = tag;
        unimplemented!()
    }

    /// Closes the breaker, ends the probe and restores the configured concurrency.
    pub fn close(&self) {
        unimplemented!()
    }

    /// Concurrency becomes `max(1, concurrency / 2)`.
    pub fn halve(&self) {
        unimplemented!()
    }

    pub fn concurrency(&self) -> usize {
        unimplemented!()
    }

    pub fn last_reason(&self) -> Option<String> {
        unimplemented!()
    }
}
