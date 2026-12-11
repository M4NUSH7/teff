//! A 1-token request before a short-lived prompt cache lapses, while a wait or a long tool runs.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use teff_provider::fallback::ModelKey;
use teff_provider::{CacheMode, CacheTtl, ChatRequest, Provider, ProviderError, StreamEvent, Usage};
use teff_store::{new_id, now_ms, rows};
use tokio::sync::mpsc::Sender;
use tokio::time::Instant;

use crate::engine::Shared;
use crate::protocol::{Event, SessionId};

/// Longest cache lifetime the kernel pings for, less the margin.
pub const PING_INTERVAL: Duration = Duration::from_secs(270);
/// Pings per wait unless `workflow.kernel.keepalive_max` says otherwise.
pub const PING_MAX: u32 = 6;

// [SOT:kernel:keepalive] How often and how many times to ping while one wait lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeepPlan {
    pub interval: Duration,
    pub max: u32,
}

impl KeepPlan {
    /// `Some` only for an explicit cache with the 5-minute lifetime.
    pub fn for_cache(mode: CacheMode, ttl: CacheTtl) -> Option<KeepPlan> {
        (mode == CacheMode::Explicit && ttl == CacheTtl::FiveMinutes).then_some(KeepPlan { interval: PING_INTERVAL, max: PING_MAX })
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
pub fn ping_request(req: &ChatRequest) -> ChatRequest {
    ChatRequest { max_output: Some(1), ..req.clone() }
}

/// Stores the last request, its provider and plan (or forgets them when `plan` is `None`).
pub fn remember(shared: &Shared, provider: &Arc<dyn Provider>, req: &ChatRequest, plan: Option<KeepPlan>) {
    let Some(slot) = shared.get::<KeepSlot>() else { return };
    let configured = shared.settings.workflow.kernel.keepalive_max;
    let kept = plan.map(|plan| Kept {
        provider: provider.clone(),
        request: req.clone(),
        // A plan still at the default count takes the configured one.
        plan: if plan.max == PING_MAX { KeepPlan { max: configured, ..plan } } else { plan },
    });
    *slot.0.lock().unwrap_or_else(|p| p.into_inner()) = kept;
}

/// Pings until dropped, each ping noted on `events`; `None` when off or nothing is remembered.
pub fn watch(shared: &Arc<Shared>, session: &SessionId, events: Sender<Event>) -> Option<WaitGuard> {
    let kernel = &shared.settings.workflow.kernel;
    if !kernel.enabled || !kernel.keepalive {
        return None;
    }
    let slot = shared.get::<KeepSlot>()?;
    let (provider, request, plan) = {
        let kept = slot.0.lock().unwrap_or_else(|p| p.into_inner());
        let kept = kept.as_ref()?;
        (kept.provider.clone(), ping_request(&kept.request), kept.plan)
    };
    let shared = shared.clone();
    let session = session.clone();
    let task = tokio::spawn(async move {
        for n in 1..=plan.max {
            tokio::time::sleep(plan.interval).await;
            note(&events, format!("ping {n} of {}", plan.max)).await;
            if let Err(e) = ping(&shared, &session, &provider, &request).await {
                note(&events, format!("ping {n} of {} failed: {e}", plan.max)).await;
            }
        }
    });
    Some(WaitGuard { task: Some(task) })
}

async fn note(events: &Sender<Event>, text: String) {
    // A closed channel means no one is watching, so the note is dropped.
    let _ = events.send(Event::StatusNote { key: "keepalive".into(), text }).await;
}

/// Sends one ping, drains its stream and records what it cost.
async fn ping(shared: &Shared, session: &SessionId, provider: &Arc<dyn Provider>, request: &ChatRequest) -> Result<(), ProviderError> {
    let started = Instant::now();
    let mut stream = provider.stream(request).await?;
    let mut usage = None;
    let mut served = None;
    while let Some(event) = stream.next().await {
        match event? {
            StreamEvent::Usage(u) => usage = Some(u),
            StreamEvent::Done { model_served, .. } => {
                served = model_served;
                break;
            }
            _ => {}
        }
    }
    let key = ModelKey { provider: provider.id().to_string(), model: request.model.clone() };
    record_usage(shared, session, &key, served, usage, started.elapsed());
    Ok(())
}

/// The `usage_log` row of a ping; a wait has no turn number, so it is written as turn 0.
fn record_usage(shared: &Shared, session: &SessionId, key: &ModelKey, served: Option<String>, usage: Option<Usage>, latency: Duration) {
    let mut row = rows::Usage {
        id: new_id(),
        session_id: session.0.clone(),
        provider: key.provider.clone(),
        model_requested: key.model.clone(),
        model_served: served,
        latency_ms: Some(latency.as_millis() as i64),
        created_at: now_ms(),
        outcome: "ok".into(),
        ..rows::Usage::default()
    };
    if let Some(u) = &usage {
        let uncached = Usage {
            input: u.input + u.cache_read + u.cache_write,
            cache_read: 0,
            cache_write: 0,
            cost_usd: None,
            ..u.clone()
        };
        row.input = u.input as i64;
        row.output = u.output as i64;
        row.cache_read = u.cache_read as i64;
        row.cache_write = u.cache_write as i64;
        row.reasoning = u.reasoning as i64;
        row.response_id = u.response_id.clone();
        row.cache_write_known = u.cache_write_known;
        row.cost_usd = u.cost_usd.or_else(|| shared.models.price(key, u));
        row.cost_uncached_usd = shared.models.price(key, &uncached);
    }
    shared.db.submit(move |tx| rows::insert_usage(tx, &row));
}

/// Holds the ping task of one wait; dropping it stops the pings.
pub struct WaitGuard {
    pub task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
