//! The source router: one source answers a whole call, the other only when the first is unavailable.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use teff_gate::ask::Use;
use teff_gate::judge::{Judge, JudgeError, JudgeReply, JudgeRequest, Limits, Tier};
use teff_gate::labels::answer_from_probabilities;
use teff_gate::protocol::{Card, Question};
use tokio::runtime::Handle;

use crate::gate::store::RequestStatus;
use crate::gate::view::judge::verdict_text;
use crate::judge_avail::{Availability, Lane, Verdict};
use crate::judge_cache::{AnswerCache, lookup};
use crate::judge_dispatch::{DispatchCfg, ItemOutcome, LaneFailure, WireLog, WireStatus, run_on_lane};
use crate::judge_remote::{answer_len, malformed_note, unreadable};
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

// [SOT:judge:primary] Gating uses go to Jev under Auto, every other use to Google, until a use is measured.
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
    measured: &[(Use, Source)],
    use_: Use,
    pref: SourcePref,
    available: &[Source],
) -> Option<Source> {
    let has = |source: Source| available.contains(&source);
    let wanted = match pref {
        SourcePref::Google => return has(Source::Google).then_some(Source::Google),
        SourcePref::Jev => return has(Source::Jev).then_some(Source::Jev),
        SourcePref::Auto => measured
            .iter()
            .find(|(u, source)| *u == use_ && has(*source))
            .map(|(_, source)| *source)
            .unwrap_or(if GATING.contains(&use_) { Source::Jev } else { Source::Google }),
    };
    if has(wanted) {
        Some(wanted)
    } else {
        available.iter().copied().find(|source| *source != wanted)
    }
}

pub fn primary_for(use_: Use, pref: SourcePref, available: &[Source]) -> Option<Source> {
    primary_with(MEASURED, use_, pref, available)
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
    pub state: LaneReportState,
    pub calibrated: Vec<Use>,
}

struct RouterState {
    last: Option<Source>,
    unavailable: Vec<Source>,
    malformed: Vec<Source>,
}

// [SOT:judge:router] One call goes whole to one source; the other gets it only when the first is unavailable.
pub struct SourceRouter {
    cfg: RouterCfg,
    lanes: Vec<LaneInfo>,
    cache: Option<Arc<dyn AnswerCache>>,
    log: Arc<dyn RequestLog>,
    notice: Arc<dyn Fn(&str) + Send + Sync>,
    handle: Handle,
    state: Mutex<RouterState>,
}

/// One lane's answers for a set of requests; `blocked` indexes the items the source refused.
struct Attempt {
    results: Vec<Result<JudgeReply, JudgeError>>,
    blocked: Vec<usize>,
    /// Whether a request left for the source; a call answered from the cache sent none.
    sent: bool,
    malformed: bool,
}

fn source_of_lane(info: &LaneInfo) -> Source {
    info.lane.transport().source()
}

fn request_status(status: WireStatus) -> RequestStatus {
    match status {
        WireStatus::Ok => RequestStatus::Ok,
        WireStatus::RateLimited => RequestStatus::RateLimited,
        WireStatus::Error => RequestStatus::Error,
    }
}

fn error_of_reason(reason: &str) -> JudgeError {
    match reason {
        "key rejected" => JudgeError::Auth,
        "timeout" => JudgeError::Timeout,
        "rate limited" => JudgeError::RateLimited,
        _ if reason.parse::<u16>().is_ok() => JudgeError::Server,
        _ => JudgeError::Unavailable("connection"),
    }
}

fn error_of_failure(fail: &LaneFailure) -> JudgeError {
    match &fail.verdict {
        Verdict::KeyRejected => JudgeError::Auth,
        Verdict::Fallback { reason, .. } => error_of_reason(reason),
        Verdict::Split => JudgeError::Unavailable("limit"),
        _ => JudgeError::Unavailable("connection"),
    }
}

/// The notice of a named source that is down.
pub(crate) fn unreachable_notice(source: Source, reason: &str) -> String {
    format!("decisions: {} is not reachable ({reason}); fixed rules answer", source.as_str())
}

fn reborrow<'a>(req: &JudgeRequest<'a>) -> JudgeRequest<'a> {
    JudgeRequest { use_: req.use_, card: req.card, questions: req.questions, context: req.context }
}

impl SourceRouter {
    pub fn new(
        cfg: RouterCfg,
        lanes: Vec<LaneInfo>,
        cache: Option<Arc<dyn AnswerCache>>,
        log: Arc<dyn RequestLog>,
        notice: Arc<dyn Fn(&str) + Send + Sync>,
        handle: Handle,
    ) -> Self {
        Self {
            cfg,
            lanes,
            cache,
            log,
            notice,
            handle,
            state: Mutex::new(RouterState { last: None, unavailable: Vec::new(), malformed: Vec::new() }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RouterState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lane_of(&self, source: Source) -> Option<&LaneInfo> {
        self.lanes.iter().find(|info| source_of_lane(info) == source)
    }

    /// The lanes' sources, in configuration order.
    fn sources(&self) -> Vec<Source> {
        self.lanes.iter().map(source_of_lane).collect()
    }

    // [SOT:judge:named-source-only] A named source is the only one tried; auto keeps the fallback order.
    /// The lanes to try, primary first.
    fn order(&self, use_: Use) -> Vec<&LaneInfo> {
        let sources = self.sources();
        let Some(primary) = primary_for(use_, self.cfg.pref, &sources) else {
            return Vec::new();
        };
        if self.cfg.pref != SourcePref::Auto {
            return self.lane_of(primary).into_iter().collect();
        }
        std::iter::once(primary)
            .chain(sources.into_iter().filter(|source| *source != primary))
            .filter_map(|source| self.lane_of(source))
            .collect()
    }

    pub fn report(&self) -> Vec<LaneReport> {
        let now = (self.cfg.now)();
        self.lanes
            .iter()
            .map(|info| {
                let source = source_of_lane(info);
                let state = match info.lane.availability(now, &info.key_tag) {
                    Availability::Closed => LaneReportState::Closed,
                    Availability::Open { .. } => LaneReportState::Open {
                        reason: info.lane.last_reason().unwrap_or_default(),
                    },
                    Availability::Probe => LaneReportState::Probe,
                };
                LaneReport {
                    source,
                    provider: info.provider.clone(),
                    model: info.lane.transport().model().to_string(),
                    state,
                    calibrated: CALIBRATED
                        .iter()
                        .filter(|(calibrated, _)| *calibrated == source)
                        .map(|(_, use_)| *use_)
                        .collect(),
                }
            })
            .collect()
    }

    /// Whole seconds until the open lane of `source` is tried again; `None` when it is not open for a set time.
    pub fn retry_in_s(&self, source: Source) -> Option<u64> {
        let info = self.lane_of(source)?;
        let now = (self.cfg.now)();
        match info.lane.availability(now, &info.key_tag) {
            Availability::Open { until: Some(until) } => Some(until.saturating_duration_since(now).as_secs()),
            _ => None,
        }
    }

    /// The source that answered last.
    pub fn serving(&self) -> Option<Source> {
        self.lock().last
    }

    fn log_wire(&self, source: Source, wire: &[WireLog]) {
        for entry in wire {
            self.log.record(source, request_status(entry.status), entry.questions);
        }
    }

    /// One whole call on one lane: cache hits are answered locally, the rest is sent as one call.
    async fn attempt(
        &self,
        info: &LaneInfo,
        reqs: &[JudgeRequest<'_>],
    ) -> Result<Attempt, LaneFailure> {
        let source = source_of_lane(info);
        let began = (self.cfg.now)();
        let model = info.lane.transport().model().to_string();
        let band = (self.cfg.bands)(source);
        let hits = self.cached_items(source, &model, reqs);
        let sent: Vec<usize> = (0..reqs.len()).filter(|i| hits[*i].is_none()).collect();
        let mut results: Vec<Result<JudgeReply, JudgeError>> =
            (0..reqs.len()).map(|_| Err(JudgeError::Unavailable("blocked"))).collect();
        for (i, hit) in hits.into_iter().enumerate() {
            let Some(probabilities) = hit else { continue };
            let answers = reqs[i]
                .questions
                .iter()
                .zip(probabilities)
                .map(|(q, p)| {
                    let mut answer = answer_from_probabilities(q, p, band, &model);
                    answer.cached = true;
                    answer
                })
                .collect();
            results[i] = Ok(JudgeReply {
                answers,
                usage: None,
                provider: info.provider.clone(),
                model: model.clone(),
                latency_ms: 0,
            });
        }
        let mut blocked = Vec::new();
        let mut malformed = false;
        if !sent.is_empty() {
            let batch: Vec<JudgeRequest<'_>> = sent.iter().map(|i| reborrow(&reqs[*i])).collect();
            let run = run_on_lane(&info.lane, &batch, &self.cfg.dispatch, &*self.cfg.now, &info.key_tag).await;
            let run = match run {
                Ok(run) => run,
                Err(fail) => {
                    self.log_wire(source, &fail.wire);
                    return Err(fail);
                }
            };
            self.log_wire(source, &run.wire);
            let latency_ms = (self.cfg.now)().saturating_duration_since(began).as_millis() as u64;
            let mut usage = run.usage.clone();
            for ((i, req), item) in sent.iter().zip(&batch).zip(run.items) {
                match item {
                    ItemOutcome::Blocked => blocked.push(*i),
                    ItemOutcome::Answered { answers } => {
                        let answers = req
                            .questions
                            .iter()
                            .enumerate()
                            .map(|(k, q)| {
                                let p = match answers.get(k).cloned().flatten() {
                                    Some(p) => p,
                                    None => {
                                        malformed = true;
                                        unreadable(req.use_, q)
                                    }
                                };
                                answer_from_probabilities(q, p, band, &run.model)
                            })
                            .collect();
                        results[*i] = Ok(JudgeReply {
                            answers,
                            // The usage of the whole call rides on its first reply, so a sum over replies is the call's.
                            usage: usage.take(),
                            provider: info.provider.clone(),
                            model: run.model.clone(),
                            latency_ms,
                        });
                    }
                }
            }
        }
        Ok(Attempt { results, blocked, sent: !sent.is_empty(), malformed })
    }

    /// Per item, the cached probabilities of every question, or `None` when any is missing.
    fn cached_items(&self, source: Source, model: &str, reqs: &[JudgeRequest<'_>]) -> Vec<Option<Vec<Vec<f32>>>> {
        let Some(cache) = &self.cache else {
            return vec![None; reqs.len()];
        };
        let items: Vec<(Card, Vec<Question>)> =
            reqs.iter().map(|r| (r.card.clone(), r.questions.to_vec())).collect();
        lookup(cache.as_ref(), source, model, &items)
            .into_iter()
            .zip(reqs)
            .map(|(found, req)| {
                // a stored placeholder has a wrong count, so it is asked again
                let fits = found.iter().zip(req.questions).all(|(p, q)| p.as_ref().is_some_and(|p| p.len() == answer_len(q)));
                if found.is_empty() || !fits {
                    None
                } else {
                    Some(found.into_iter().flatten().collect())
                }
            })
            .collect()
    }

    // [SOT:judge:notice] The notice texts: first served, a switch with its reason, and available again.
    fn announce(&self, served: Source, failed: Option<(Source, String)>) {
        let text = {
            let mut state = self.lock();
            let was_down = state.unavailable.contains(&served);
            state.unavailable.retain(|source| *source != served);
            if let Some((source, _)) = &failed
                && !state.unavailable.contains(source)
            {
                state.unavailable.push(*source);
            }
            let changed = state.last != Some(served);
            state.last = Some(served);
            match failed {
                Some((source, reason)) if changed => Some(format!(
                    "decisions: {} ({} unavailable: {reason})",
                    served.as_str(),
                    source.as_str()
                )),
                Some(_) => None,
                None if was_down => Some(format!("decisions: {} (available again)", served.as_str())),
                None if changed => Some(format!("decisions: {}", served.as_str())),
                None => None,
            }
        };
        if let Some(text) = text {
            (self.notice)(&text);
        }
    }

    /// A new prompt: an unreadable reply is reported again.
    pub(crate) fn new_turn(&self) {
        self.lock().malformed.clear();
    }

    fn note_malformed(&self, source: Source) {
        let fresh = {
            let mut state = self.lock();
            let fresh = !state.malformed.contains(&source);
            if fresh {
                state.malformed.push(source);
            }
            fresh
        };
        if fresh {
            (self.notice)(&malformed_note(source, "the reply had no usable answer"));
        }
    }

    /// The questions a source refused get one try on the next lane in order.
    async fn retry_blocked(
        &self,
        next: Option<&LaneInfo>,
        reqs: &[JudgeRequest<'_>],
        blocked: &[usize],
        results: &mut [Result<JudgeReply, JudgeError>],
    ) {
        let Some(info) = next else { return };
        if matches!(info.lane.availability((self.cfg.now)(), &info.key_tag), Availability::Open { .. }) {
            return;
        }
        let batch: Vec<JudgeRequest<'_>> = blocked.iter().map(|i| reborrow(&reqs[*i])).collect();
        if let Ok(second) = self.attempt(info, &batch).await {
            for (i, reply) in blocked.iter().zip(second.results) {
                results[*i] = reply;
            }
        }
    }

    async fn route(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        if reqs.is_empty() {
            return Vec::new();
        }
        let order = self.order(reqs[0].use_);
        let mut last_error = JudgeError::Unavailable("no source");
        let mut failed = None;
        let mut down: Vec<Source> = Vec::new();
        for (position, info) in order.iter().enumerate() {
            let source = source_of_lane(info);
            if matches!(info.lane.availability((self.cfg.now)(), &info.key_tag), Availability::Open { .. }) {
                let reason = info.lane.last_reason().unwrap_or_default();
                last_error = error_of_reason(&reason);
                failed = Some((source, reason));
                down.push(source);
                continue;
            }
            match self.attempt(info, reqs).await {
                Err(fail) => {
                    last_error = error_of_failure(&fail);
                    failed = Some((source, fail.reason));
                    down.push(source);
                }
                Ok(mut attempt) => {
                    if !attempt.blocked.is_empty() {
                        let next = order.get(position + 1).copied();
                        self.retry_blocked(next, reqs, &attempt.blocked, &mut attempt.results).await;
                    }
                    if attempt.sent {
                        self.announce(source, failed);
                        if attempt.malformed {
                            self.note_malformed(source);
                        }
                    }
                    // a cached verdict is still the model's, so it is shown too
                    if let Some(Ok(reply)) = attempt.results.first()
                        && let Some(answer) = reply.answers.first()
                        && let Some(text) = verdict_text(source, reqs[0].use_, answer)
                    {
                        (self.notice)(&text);
                    }
                    return attempt.results;
                }
            }
        }
        if self.cfg.pref != SourcePref::Auto {
            if let Some((source, reason)) = failed {
                let text = {
                    let mut state = self.lock();
                    let fresh = !state.unavailable.contains(&source);
                    if fresh {
                        state.unavailable.push(source);
                    }
                    state.last = None;
                    fresh.then(|| unreachable_notice(source, &reason))
                };
                if let Some(text) = text {
                    (self.notice)(&text);
                }
            }
        } else {
            let mut state = self.lock();
            for source in down {
                if !state.unavailable.contains(&source) {
                    state.unavailable.push(source);
                }
            }
        }
        reqs.iter().map(|_| Err(last_error)).collect()
    }
}

impl Judge for SourceRouter {
    fn tier(&self) -> Tier {
        Tier::Remote
    }

    fn leaves_machine(&self) -> bool {
        true
    }

    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: self.cfg.max_card_tokens }
    }

    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        let run = || self.handle.block_on(self.route(reqs));
        // block_on panics on a thread inside a runtime, so run it on a scoped thread there.
        if Handle::try_current().is_ok() {
            std::thread::scope(|s| match s.spawn(run).join() {
                Ok(replies) => replies,
                Err(panic) => std::panic::resume_unwind(panic),
            })
        } else {
            run()
        }
    }

    fn usable(&self) -> bool {
        let now = (self.cfg.now)();
        self.lanes
            .iter()
            .any(|info| !matches!(info.lane.availability(now, &info.key_tag), Availability::Open { .. }))
    }

    fn describe(&self) -> Option<(String, String)> {
        let served = self.lock().last.and_then(|source| self.lane_of(source));
        let info = served.or_else(|| self.lanes.first())?;
        Some((info.provider.clone(), info.lane.transport().model().to_string()))
    }
}
