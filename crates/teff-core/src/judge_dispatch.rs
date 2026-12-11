//! Sends one call to one lane in parallel groups and applies the verdict of each failure.

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use futures_util::{StreamExt, stream};
use teff_gate::judge::{JudgeRequest, JudgeUsage};

use crate::judge_avail::{Lane, Verdict, classify};
use crate::judge_shape::{halve, plan_groups};
use crate::judge_transport::{TransportError, TransportReply};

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

/// What one group sent; `result` is `None` when the call was aborted before the group had one.
struct Sent {
    group: Range<usize>,
    wire: Vec<WireLog>,
    result: Option<Result<TransportReply, TransportError>>,
}

// [SOT:judge:dispatch] One call on one lane: plan, send in parallel, apply each verdict, keep no partial answers.
pub async fn run_on_lane(
    lane: &Lane,
    reqs: &[JudgeRequest<'_>],
    cfg: &DispatchCfg,
    now: &dyn Fn() -> Instant,
    key_tag: &str,
) -> Result<LaneRun, LaneFailure> {
    run_on_lane_holding(lane, reqs, cfg, now, key_tag, false).await
}

/// [`run_on_lane`] for a caller that says with `holds_probe` that it took the probe with `take_probe`.
pub async fn run_on_lane_holding(
    lane: &Lane,
    reqs: &[JudgeRequest<'_>],
    cfg: &DispatchCfg,
    now: &dyn Fn() -> Instant,
    key_tag: &str,
    holds_probe: bool,
) -> Result<LaneRun, LaneFailure> {
    let probe = lane.take_probe(now()) || (holds_probe && lane.probing());
    let mut answered = false;
    let mut malformed = false;
    let concurrency = lane.concurrency();
    let aborted = AtomicBool::new(false);
    let mut items: Vec<ItemOutcome> = reqs.iter().map(unanswered).collect();
    let mut model = None;
    let mut usage = None;
    let mut wire = Vec::new();
    let mut failure: Option<(String, Verdict)> = None;
    let mut pending = plan_groups(reqs, &lane.transport().limits(), &|text| (cfg.count)(text));

    while !pending.is_empty() && failure.is_none() {
        let sends = std::mem::take(&mut pending)
            .into_iter()
            .map(|group| send_group(lane, reqs, group, cfg, &aborted));
        let mut replies = stream::iter(sends).buffer_unordered(concurrency);
        // After a failure the requests in flight are still drained, so the wire log holds every one sent.
        while let Some(sent) = replies.next().await {
            wire.extend(sent.wire);
            let Some(result) = sent.result else { continue };
            if failure.is_some() {
                continue;
            }
            let group = sent.group;
            let error = match result {
                Ok(reply) => {
                    for (item, answers) in items[group].iter_mut().zip(reply.answers) {
                        *item = ItemOutcome::Answered { answers };
                    }
                    model = Some(reply.model);
                    usage = add_usage(usage, reply.usage);
                    answered = true;
                    continue;
                }
                Err(error) => error,
            };
            match classify(&error, cfg.cooldown) {
                Verdict::Split => match halve(group) {
                    Some((left, right)) => pending.extend([left, right]),
                    None => {
                        // A probe that fails reopens the lane, whatever failed it.
                        if probe {
                            lane.open(now(), cfg.cooldown, "limit");
                        }
                        failure = Some(("limit".to_string(), Verdict::Split));
                    }
                },
                Verdict::Blocked => match halve(group.clone()) {
                    Some((left, right)) => pending.extend([left, right]),
                    None => {
                        items[group.start] = ItemOutcome::Blocked;
                        answered = true;
                    }
                },
                // The items of the group keep their all-`None` answers.
                Verdict::Malformed => malformed = true,
                Verdict::KeyRejected => {
                    lane.reject_key(key_tag);
                    failure = Some(("key rejected".to_string(), Verdict::KeyRejected));
                }
                Verdict::Fallback {
                    open_for,
                    halve,
                    reason,
                } => {
                    failure = Some(fall_back(lane, now(), open_for, halve, reason));
                }
                // `send_group` already waited once, so this is the second short 429.
                Verdict::RetrySame(_) => {
                    failure = Some(fall_back(
                        lane,
                        now(),
                        cfg.cooldown,
                        true,
                        "rate limited".to_string(),
                    ));
                }
            }
            if failure.is_some() {
                aborted.store(true, Ordering::SeqCst);
            }
        }
    }

    if let Some((reason, verdict)) = failure {
        return Err(LaneFailure {
            reason,
            verdict,
            wire,
        });
    }
    if probe {
        // A probe that got only malformed replies reopens the lane.
        if malformed && !answered {
            lane.open(now(), cfg.cooldown, "malformed");
        } else {
            lane.close();
        }
    }
    let model = model.unwrap_or_else(|| lane.transport().model().to_string());
    Ok(LaneRun {
        items,
        model,
        usage,
        wire,
    })
}

/// Sends one group, and once more after a short 429.
async fn send_group(
    lane: &Lane,
    reqs: &[JudgeRequest<'_>],
    group: Range<usize>,
    cfg: &DispatchCfg,
    aborted: &AtomicBool,
) -> Sent {
    let batch = &reqs[group.clone()];
    let questions: usize = batch.iter().map(|r| r.questions.len()).sum();
    let timeout = if batch.len() == 1 && questions == 1 {
        cfg.single_timeout
    } else {
        cfg.batch_timeout
    };
    let mut wire = Vec::new();
    let mut retried = false;
    let result = loop {
        if aborted.load(Ordering::SeqCst) {
            break None;
        }
        let result = lane.transport().send(batch, timeout).await;
        let status = match &result {
            Ok(_) => WireStatus::Ok,
            Err(TransportError::RateLimited { .. }) => WireStatus::RateLimited,
            Err(_) => WireStatus::Error,
        };
        wire.push(WireLog {
            status,
            questions: questions as u32,
        });
        if let Err(error) = &result
            && !retried
            && let Verdict::RetrySame(delay) = classify(error, cfg.cooldown)
        {
            (cfg.sleep)(delay).await;
            retried = true;
            continue;
        }
        break Some(result);
    };
    Sent {
        group,
        wire,
        result,
    }
}

fn unanswered(req: &JudgeRequest<'_>) -> ItemOutcome {
    ItemOutcome::Answered {
        answers: vec![None; req.questions.len()],
    }
}

fn fall_back(
    lane: &Lane,
    now: Instant,
    open_for: Duration,
    halve: bool,
    reason: String,
) -> (String, Verdict) {
    lane.open(now, open_for, reason.clone());
    if halve {
        lane.halve();
    }
    (
        reason.clone(),
        Verdict::Fallback {
            open_for,
            halve,
            reason,
        },
    )
}

fn add_usage(total: Option<JudgeUsage>, more: Option<JudgeUsage>) -> Option<JudgeUsage> {
    match (total, more) {
        (Some(a), Some(b)) => Some(JudgeUsage {
            input_tokens: a.input_tokens + b.input_tokens,
            output_tokens: a.output_tokens + b.output_tokens,
            cost_usd: match (a.cost_usd, b.cost_usd) {
                (Some(x), Some(y)) => Some(x + y),
                (x, y) => x.or(y),
            },
        }),
        (a, b) => a.or(b),
    }
}
