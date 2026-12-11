//! Retry verdicts and the per-source breaker: the pure availability policy of one lane.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::judge_transport::{DecisionTransport, TransportError};

/// A 429 delay at or under this is waited out on the same lane.
pub const SHORT_RETRY: Duration = Duration::from_secs(2);
/// The longest a lane stays open for one failure.
pub const MAX_OPEN: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    RetrySame(Duration),
    Fallback {
        open_for: Duration,
        halve: bool,
        reason: String,
    },
    KeyRejected,
    Split,
    Blocked,
    Malformed,
}

// [SOT:judge:classify] The A.7 trigger table: one transport error becomes one verdict.
pub fn classify(err: &TransportError, cooldown: Duration) -> Verdict {
    let fallback = |open_for: Duration, halve: bool, reason: &str| Verdict::Fallback {
        open_for,
        halve,
        reason: reason.to_string(),
    };
    match err {
        TransportError::Timeout => fallback(cooldown, false, "timeout"),
        TransportError::Server { status } => fallback(cooldown, false, &status.to_string()),
        TransportError::RateLimited {
            retry_after: Some(delay),
        } if *delay <= SHORT_RETRY => Verdict::RetrySame(*delay),
        TransportError::RateLimited {
            retry_after: Some(delay),
        } => fallback((*delay).min(MAX_OPEN), true, "rate limited"),
        TransportError::RateLimited { retry_after: None } => {
            fallback(cooldown, true, "rate limited")
        }
        TransportError::Auth => Verdict::KeyRejected,
        TransportError::LimitExceeded { .. } => Verdict::Split,
        TransportError::Blocked { .. } => Verdict::Blocked,
        TransportError::Malformed => Verdict::Malformed,
        TransportError::Unavailable(why) => fallback(cooldown, false, why),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Closed,
    /// `until` is `None` while the key is rejected.
    Open {
        until: Option<Instant>,
    },
    Probe,
}

#[derive(Debug, Default)]
struct LaneState {
    open_until: Option<Instant>,
    probing: bool,
    rejected_tag: Option<String>,
    reason: Option<String>,
    concurrency: usize,
}

// [SOT:judge:breaker] One transport with its breaker, its probe and its current concurrency.
pub struct Lane {
    transport: Arc<dyn DecisionTransport>,
    configured: usize,
    state: Mutex<LaneState>,
}

impl Lane {
    pub fn new(transport: Arc<dyn DecisionTransport>, concurrency: usize) -> Lane {
        let configured = concurrency.max(1);
        let state = LaneState {
            concurrency: configured,
            ..LaneState::default()
        };
        Lane {
            transport,
            configured,
            state: Mutex::new(state),
        }
    }

    pub fn transport(&self) -> &Arc<dyn DecisionTransport> {
        &self.transport
    }

    pub fn availability(&self, now: Instant, key_tag: &str) -> Availability {
        let state = self.lock();
        if state.rejected_tag.as_deref() == Some(key_tag) {
            return Availability::Open { until: None };
        }
        match state.open_until {
            None => Availability::Closed,
            Some(until) if now < until || state.probing => {
                Availability::Open { until: Some(until) }
            }
            Some(_) => Availability::Probe,
        }
    }

    /// True once per probe window: the first caller after the deadline gets the probe.
    pub fn take_probe(&self, now: Instant) -> bool {
        let mut state = self.lock();
        let due = !state.probing && state.open_until.is_some_and(|until| now >= until);
        state.probing |= due;
        due
    }

    /// True while a taken probe has no result yet.
    pub(crate) fn probing(&self) -> bool {
        self.lock().probing
    }

    pub fn open(&self, now: Instant, open_for: Duration, reason: impl Into<String>) {
        let mut state = self.lock();
        state.open_until = Some(now + open_for);
        state.probing = false;
        state.reason = Some(reason.into());
    }

    pub fn reject_key(&self, tag: &str) {
        let mut state = self.lock();
        state.rejected_tag = Some(tag.to_string());
        state.probing = false;
        state.reason = Some("key rejected".to_string());
    }

    /// Closes the breaker, ends the probe and restores the configured concurrency.
    pub fn close(&self) {
        let mut state = self.lock();
        state.open_until = None;
        state.probing = false;
        state.rejected_tag = None;
        state.concurrency = self.configured;
    }

    /// Concurrency becomes `max(1, concurrency / 2)`.
    pub fn halve(&self) {
        let mut state = self.lock();
        state.concurrency = (state.concurrency / 2).max(1);
    }

    pub fn concurrency(&self) -> usize {
        self.lock().concurrency
    }

    pub fn last_reason(&self) -> Option<String> {
        self.lock().reason.clone()
    }

    fn lock(&self) -> MutexGuard<'_, LaneState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}
