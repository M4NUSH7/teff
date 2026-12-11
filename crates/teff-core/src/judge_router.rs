//! The source router: one source answers a whole call, the other only when the first is unavailable.

use std::sync::Arc;
use std::time::Instant;

use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use tokio::runtime::Handle;

use crate::gate::store::RequestStatus;
use crate::judge_avail::Lane;
use crate::judge_cache::AnswerCache;
use crate::judge_dispatch::DispatchCfg;
use crate::judge_transport::Source;

/// Which source a call goes to first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePref {
    Auto,
    Google,
    Jev,
}

/// The uses whose wrong answer would open a gate; their thresholds were set on Jev.
pub const GATING: [Use; 5] = [
    Use::ShellRisk,
    Use::OverrideIntent,
    Use::Scope,
    Use::Contradiction,
    Use::Requirement,
];

/// Uses the judge bench measured as better on one source; empty until the bench fills it.
pub const MEASURED: &[(Use, Source)] = &[];

/// `(Jev, use)` for each use in `GATING`.
pub const CALIBRATED: &[(Source, Use)] = &[
    (Source::Jev, Use::ShellRisk),
    (Source::Jev, Use::OverrideIntent),
    (Source::Jev, Use::Scope),
    (Source::Jev, Use::Contradiction),
    (Source::Jev, Use::Requirement),
];

/// `primary_for` over a given `measured` table (the rows of `MEASURED` in production).
pub fn primary_with(
    _measured: &[(Use, Source)],
    _use_: Use,
    _pref: SourcePref,
    _available: &[Source],
) -> Option<Source> {
    unimplemented!()
}

pub fn primary_for(_use_: Use, _pref: SourcePref, _available: &[Source]) -> Option<Source> {
    unimplemented!()
}

/// One lane with the provider id and key tag it was built from.
pub struct LaneInfo {
    pub lane: Arc<Lane>,
    pub provider: String,
    pub key_tag: String,
}

/// Receives one row per wire request.
pub trait RequestLog: Send + Sync {
    fn record(&self, source: Source, status: RequestStatus, questions: u32);
}

pub struct RouterCfg {
    pub pref: SourcePref,
    pub dispatch: DispatchCfg,
    pub bands: Arc<dyn Fn(Source) -> (f32, f32) + Send + Sync>,
    pub max_card_tokens: usize,
    pub now: Arc<dyn Fn() -> Instant + Send + Sync>,
}

/// The breaker state of one lane as `report` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneReportState {
    Closed,
    Open { reason: String },
    Probe,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaneReport {
    pub source: Source,
    pub provider: String,
    pub model: String,
    pub consent: bool,
    pub state: LaneReportState,
    pub calibrated: Vec<Use>,
}

pub struct SourceRouter {
    _stub: (),
}

impl SourceRouter {
    pub fn new(
        _cfg: RouterCfg,
        _lanes: Vec<LaneInfo>,
        _consent: Arc<dyn Fn(Source) -> bool + Send + Sync>,
        _cache: Option<Arc<dyn AnswerCache>>,
        _log: Arc<dyn RequestLog>,
        _notice: Arc<dyn Fn(&str) + Send + Sync>,
        _handle: Handle,
    ) -> Self {
        unimplemented!()
    }

    pub fn report(&self) -> Vec<LaneReport> {
        unimplemented!()
    }

    /// The source that answered last.
    pub fn serving(&self) -> Option<Source> {
        unimplemented!()
    }
}

impl Judge for SourceRouter {
    fn tier(&self) -> Tier {
        unimplemented!()
    }

    fn leaves_machine(&self) -> bool {
        unimplemented!()
    }

    fn limits(&self) -> Limits {
        unimplemented!()
    }

    fn ask_batch(&self, _reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        unimplemented!()
    }

    fn usable(&self) -> bool {
        unimplemented!()
    }

    fn describe(&self) -> Option<(String, String)> {
        unimplemented!()
    }
}
