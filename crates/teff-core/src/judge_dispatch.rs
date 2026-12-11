//! Sends one call to one lane in parallel groups and applies the verdict of each failure.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use teff_gate::judge::{JudgeRequest, JudgeUsage};

use crate::judge_avail::{Lane, Verdict};

pub struct DispatchCfg {
    pub single_timeout: Duration,
    pub batch_timeout: Duration,
    pub cooldown: Duration,
    pub count: Arc<dyn Fn(&str) -> usize + Send + Sync>,
    pub sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemOutcome {
    Answered { answers: Vec<Option<Vec<f32>>> },
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireStatus {
    Ok,
    RateLimited,
    Error,
}

/// One HTTP request actually sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireLog {
    pub status: WireStatus,
    pub questions: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaneRun {
    pub items: Vec<ItemOutcome>,
    pub model: String,
    pub usage: Option<JudgeUsage>,
    pub wire: Vec<WireLog>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaneFailure {
    pub reason: String,
    pub verdict: Verdict,
    pub wire: Vec<WireLog>,
}

// [SOT:judge:dispatch] One call on one lane: plan, send in parallel, apply each verdict, keep no partial answers.
pub async fn run_on_lane(
    lane: &Lane,
    reqs: &[JudgeRequest<'_>],
    cfg: &DispatchCfg,
    now: &dyn Fn() -> Instant,
    key_tag: &str,
) -> Result<LaneRun, LaneFailure> {
    let _ = (lane, reqs, cfg, now, key_tag);
    unimplemented!()
}
