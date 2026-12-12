//! The two runners of a job and what they share; provider text is stored and reported, never executed.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use teff_provider::batch::{BatchHandle, BatchReply, BatchRequest, BatchState};
use teff_provider::fallback::ModelKey;
use teff_provider::{Part, Provider, ProviderError, Usage};
use teff_store::{Db, blobs, new_id, now_ms, rows};
use tokio::sync::mpsc::Sender;

use super::BatchApi;
use super::report::{render_report, report_path, write_report};
use super::store::{self, Finish, Job, Outcome};
use crate::models::Models;
use crate::protocol::{Event, TextKind};

pub const POLL_SECS: u64 = 60;
pub const MAX_POLL_ERRORS: u32 = 10;
const ERROR_CHARS: usize = 500;

/// The jobs whose runner lives in this process, and the jobs being collected right now.
#[derive(Default)]
pub struct Live {
    flags: Mutex<HashMap<String, Arc<AtomicBool>>>,
    collecting: Mutex<HashSet<String>>,
}

impl Live {
    pub fn register(self: &Arc<Self>, id: &str) -> Registration {
        let flag = Arc::new(AtomicBool::new(false));
        lock(&self.flags).insert(id.to_string(), flag.clone());
        Registration { live: self.clone(), id: id.to_string(), flag }
    }

    pub fn is_live(&self, id: &str) -> bool {
        lock(&self.flags).contains_key(id)
    }

    /// Asks the runner of `id` to stop before its next item; false when none runs here.
    pub fn cancel(&self, id: &str) -> bool {
        match lock(&self.flags).get(id) {
            Some(flag) => {
                flag.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    fn claim(self: &Arc<Self>, id: &str) -> Option<Claim> {
        lock(&self.collecting)
            .insert(id.to_string())
            .then(|| Claim { live: self.clone(), id: id.to_string() })
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A runner's entry in [`Live`]; dropping it removes the entry.
pub struct Registration {
    live: Arc<Live>,
    id: String,
    flag: Arc<AtomicBool>,
}

impl Registration {
    pub fn cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        lock(&self.live.flags).remove(&self.id);
    }
}

struct Claim {
    live: Arc<Live>,
    id: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.live.collecting).remove(&self.id);
    }
}

/// What a runner holds: clones of the session's db, models and event sender.
#[derive(Clone)]
pub struct Ctx {
    pub db: Arc<Db>,
    pub models: Arc<dyn Models>,
    pub events: Sender<Event>,
    pub folder: PathBuf,
    pub poll: Duration,
    pub live: Arc<Live>,
}

impl Ctx {
    pub async fn note(&self, text: String) {
        let _ = self.events.send(Event::Text { kind: TextKind::Finding, text, done: true }).await;
    }

    pub async fn warn(&self, message: String) {
        let _ = self.events.send(Event::Error { message }).await;
    }
}

#[derive(Default, Clone, Copy)]
struct Totals {
    cost: Option<f64>,
    saved: Option<f64>,
}

impl Totals {
    fn add(&mut self, other: Totals) {
        let sum = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (None, None) => None,
            _ => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
        };
        self.cost = sum(self.cost, other.cost);
        self.saved = sum(self.saved, other.saved);
    }
}

fn clip(text: &str) -> String {
    text.chars().take(ERROR_CHARS).collect()
}

pub fn shape_name(handle: &BatchHandle) -> String {
    match serde_json::to_value(handle.shape) {
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

/// The remote handle a stored job was submitted with.
pub fn handle_of(job: &Job) -> Option<BatchHandle> {
    Some(BatchHandle {
        remote_id: job.remote_id.clone().filter(|s| !s.is_empty())?,
        shape: serde_json::from_value(Value::String(job.shape.clone()?)).ok()?,
        count: u32::try_from(job.total).ok()?,
    })
}

fn key_of(job: &Job) -> ModelKey {
    ModelKey { provider: job.provider.clone(), model: job.model.clone() }
}

/// Stores one ok item and its `usage_log` row; the cost is the price times `1 - discount`.
fn store_ok(cx: &Ctx, job: &Job, idx: i64, reply: &BatchReply, latency_ms: Option<i64>) -> Result<Totals, String> {
    let sha = blobs::put(&cx.db, &cx.folder, reply.text.as_bytes()).map_err(|e| e.to_string())?;
    let key = key_of(job);
    let u = &reply.usage;
    let keep = 1.0 - job.discount;
    let price = cx.models.price(&key, u);
    let uncached = cx
        .models
        .price(&key, &Usage { input: u.input + u.cache_read + u.cache_write, cache_read: 0, cache_write: 0, cost_usd: None, ..u.clone() });
    let cost = price.map(|p| p * keep);
    // [SOT:store:role-column] A batch call is stored under the role `batch` in `usage_log.role`.
    let usage = job.session_id.as_ref().map(|session| rows::Usage {
        id: new_id(),
        session_id: session.clone(),
        turn: 0,
        provider: job.provider.clone(),
        model_requested: job.model.clone(),
        model_served: reply.model_served.clone(),
        input: u.input as i64,
        output: u.output as i64,
        cache_read: u.cache_read as i64,
        cache_write: u.cache_write as i64,
        reasoning: u.reasoning as i64,
        response_id: u.response_id.clone(),
        cache_write_known: u.cache_write_known,
        cost_usd: cost,
        latency_ms,
        created_at: now_ms(),
        agent_type: Some("batch".into()),
        outcome: "ok".into(),
        cost_uncached_usd: uncached.map(|p| p * keep),
        ..rows::Usage::default()
    });
    let out = Outcome { status: "ok", result_sha: Some(sha), error: None, tokens: Some(u.clone()), usage };
    let recorded = store::record(&cx.db, &job.id, idx, out).map_err(|e| e.to_string())?;
    Ok(if recorded { Totals { cost, saved: price.map(|p| p * job.discount) } } else { Totals::default() })
}

fn store_error(cx: &Ctx, job: &Job, idx: i64, message: &str) -> Result<(), String> {
    let out = Outcome { status: "error", result_sha: None, error: Some(clip(message)), tokens: None, usage: None };
    store::record(&cx.db, &job.id, idx, out).map(|_| ()).map_err(|e| e.to_string())
}

/// Ends a job: settles pending items, stores totals, writes the report when asked, prints the closing line.
async fn conclude(cx: &Ctx, job_id: &str, state: &str, error: Option<&str>, totals: Totals, report: bool) {
    let settled = match state {
        "cancelled" => store::settle_pending(&cx.db, job_id, "cancelled", None),
        "expired" => store::settle_pending(&cx.db, job_id, "error", Some("the batch expired")),
        _ => Ok(()),
    };
    let finish = Finish { state, error, cost_usd: totals.cost, saved_usd: totals.saved, report_path: None };
    match settled.and_then(|()| store::finish(&cx.db, job_id, finish)) {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            cx.warn(format!("batch {}: could not store the end of the job: {e}", store::short(job_id))).await;
            return;
        }
    }
    let path = if report { write_job_report(cx, job_id).await } else { None };
    let (Ok(Some(job)), Ok(items)) = (store::job(&cx.db, job_id), store::items(&cx.db, job_id)) else { return };
    let count = |s: &str| items.iter().filter(|i| i.status == s).count();
    let at = path.map(|p| format!("; report {}", p.display())).unwrap_or_default();
    if state == "ended" {
        cx.note(format!("batch {} finished: {} ok, {} failed{at}", job.short(), count("ok"), count("error"))).await;
        return;
    }
    let why = error.map(|e| format!(": {e}")).unwrap_or_default();
    let line = format!(
        "batch {} {state}{why} ({} ok, {} failed, {} not run){at}",
        job.short(),
        count("ok"),
        count("error"),
        count("pending") + count("cancelled")
    );
    if state == "cancelled" {
        cx.note(line).await;
    } else {
        cx.warn(line).await;
    }
}

/// Renders and writes the job's report from the stored rows; the path, or `None` after a warning.
pub async fn write_job_report(cx: &Ctx, job_id: &str) -> Option<PathBuf> {
    let short = store::short(job_id).to_string();
    let (job, items) = match (store::job(&cx.db, job_id), store::items(&cx.db, job_id)) {
        (Ok(Some(job)), Ok(items)) => (job, items),
        _ => {
            cx.warn(format!("batch {short}: could not read the job to write its report")).await;
            return None;
        }
    };
    let folder = cx.folder.clone();
    let texts = move |sha: &str| blobs::get(&folder, sha).ok().and_then(|b| String::from_utf8(b).ok());
    let text = render_report(&job, &items, &texts);
    let path = report_path(&cx.folder, job_id);
    let stored = write_report(&path, &text)
        .map_err(|e| e.to_string())
        .and_then(|()| store::set_report(&cx.db, job_id, &path.to_string_lossy()).map_err(|e| e.to_string()));
    match stored {
        Ok(()) => Some(path),
        Err(e) => {
            cx.warn(format!("batch {short}: could not write the report: {e}")).await;
            None
        }
    }
}

/// A job that cannot go on: its state `failed`, its pending items left as they are.
pub async fn fail(cx: &Ctx, job_id: &str, message: &str) {
    let message = clip(message);
    match store::finish(&cx.db, job_id, Finish { state: "failed", error: Some(&message), cost_usd: None, saved_usd: None, report_path: None }) {
        Ok(true) => cx.warn(format!("batch {} failed: {message}", store::short(job_id))).await,
        Ok(false) => {}
        Err(e) => cx.warn(format!("batch {}: could not store the failure ({message}): {e}", store::short(job_id))).await,
    }
}

/// A `running` job with no runner in this process: it died with its process.
pub async fn mark_interrupted(cx: &Ctx, job_id: &str) {
    fail(cx, job_id, "interrupted").await;
}

pub enum Check {
    Waiting,
    Done,
}

/// Polls a remote job once and on `Ended` collects it; `Err` is a transient failure to retry.
pub async fn check_remote(cx: &Ctx, api: &dyn BatchApi, job: &Job) -> Result<Check, String> {
    let handle = handle_of(job).ok_or_else(|| "the job has no remote batch id".to_string())?;
    match api.poll(&handle).await.map_err(|e| e.to_string())? {
        BatchState::InProgress { done, .. } => {
            store::set_progress(&cx.db, &job.id, i64::from(done)).map_err(|e| e.to_string())?;
            Ok(Check::Waiting)
        }
        BatchState::Ended => {
            collect_remote(cx, api, job, &handle).await?;
            Ok(Check::Done)
        }
        BatchState::Failed(message) => {
            fail(cx, &job.id, &message).await;
            Ok(Check::Done)
        }
        BatchState::Expired => {
            conclude(cx, &job.id, "expired", Some("the batch expired"), Totals::default(), false).await;
            Ok(Check::Done)
        }
        BatchState::Cancelled => {
            conclude(cx, &job.id, "cancelled", None, Totals::default(), false).await;
            Ok(Check::Done)
        }
    }
}

/// Fetches the results of an ended batch. An ended job is never fetched twice.
async fn collect_remote(cx: &Ctx, api: &dyn BatchApi, job: &Job, handle: &BatchHandle) -> Result<(), String> {
    let Some(_claim) = cx.live.claim(&job.id) else { return Ok(()) };
    match store::job(&cx.db, &job.id) {
        Ok(Some(fresh)) if fresh.is_open() => {}
        Ok(_) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    }
    let results = api.fetch(handle).await.map_err(|e| e.to_string())?;
    let items = store::items(&cx.db, &job.id).map_err(|e| e.to_string())?;
    let mut totals = Totals::default();
    for result in results {
        let Some(item) = items.iter().find(|i| i.custom_id == result.custom_id && i.status == "pending") else { continue };
        match result.outcome {
            Ok(reply) => totals.add(store_ok(cx, job, item.idx, &reply, None)?),
            Err(message) => store_error(cx, job, item.idx, &message)?,
        }
    }
    store::settle_pending(&cx.db, &job.id, "error", Some("no result returned")).map_err(|e| e.to_string())?;
    conclude(cx, &job.id, "ended", None, totals, true).await;
    Ok(())
}

// [SOT:batch:run] Remote runner: submit once, poll until the batch ends, store, report.
pub async fn drive_remote(cx: Ctx, api: Arc<dyn BatchApi>, job: Job, reqs: Vec<BatchRequest>, _registration: Registration) {
    let handle = match api.submit(&reqs).await {
        Ok(handle) => handle,
        Err(e) => return fail(&cx, &job.id, &e.to_string()).await,
    };
    if let Err(e) = store::set_remote(&cx.db, &job.id, &handle.remote_id, &shape_name(&handle)) {
        return fail(&cx, &job.id, &format!("could not store the remote batch id: {e}")).await;
    }
    if matches!(store::job(&cx.db, &job.id), Ok(Some(fresh)) if fresh.state == "cancelled") {
        if let Err(e) = api.cancel(&handle).await {
            cx.warn(format!("batch {}: the provider refused the cancel: {e}", store::short(&job.id))).await;
        }
        let _ = store::settle_pending(&cx.db, &job.id, "cancelled", None);
        return;
    }
    let mut errors = 0;
    loop {
        tokio::time::sleep(cx.poll).await;
        let fresh = match store::job(&cx.db, &job.id) {
            Ok(Some(fresh)) if fresh.is_open() => fresh,
            _ => return,
        };
        match check_remote(&cx, api.as_ref(), &fresh).await {
            Ok(Check::Waiting) => errors = 0,
            Ok(Check::Done) => return,
            Err(e) => {
                errors += 1;
                if errors >= MAX_POLL_ERRORS {
                    return fail(&cx, &job.id, &format!("{MAX_POLL_ERRORS} failed checks in a row; the last: {e}")).await;
                }
            }
        }
    }
}

/// Cancels a remote job: the API call when there is a handle, then the stored state.
pub async fn cancel_remote(cx: &Ctx, api: Option<&dyn BatchApi>, job: &Job) -> Result<(), String> {
    if let (Some(api), Some(handle)) = (api, handle_of(job)) {
        api.cancel(&handle).await.map_err(|e| e.to_string())?;
    }
    conclude(cx, &job.id, "cancelled", None, Totals::default(), false).await;
    Ok(())
}

/// Cancels a sequential job whose runner is gone.
pub async fn cancel_stored(cx: &Ctx, job: &Job) {
    conclude(cx, &job.id, "cancelled", None, Totals::default(), true).await;
}

fn reply_of(turn: teff_provider::Turn) -> BatchReply {
    let text = turn
        .message
        .parts
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("");
    BatchReply { text, usage: turn.usage.unwrap_or_default(), model_served: turn.model_served }
}

// Sequential runner: one streamed request per item, the shared prefix cached.
pub async fn drive_sequential(cx: Ctx, provider: Arc<dyn Provider>, job: Job, reqs: Vec<BatchRequest>, registration: Registration) {
    let key = key_of(&job);
    // The provider is fixed for the run, so the key it was connected with is read once, before any request.
    let used = cx.models.key_in_use(&key);
    let mut totals = Totals::default();
    let mut stop: Option<String> = None;
    for (idx, req) in reqs.iter().enumerate() {
        if registration.cancelled() {
            break;
        }
        let started = Instant::now();
        let turn = match provider.stream(&req.request).await {
            Ok(stream) => teff_provider::collect(stream).await,
            Err(e) => Err(e),
        };
        let latency = Some(started.elapsed().as_millis() as i64);
        let stored = match turn {
            Ok(turn) => store_ok(&cx, &job, idx as i64, &reply_of(turn), latency).map(|t| totals.add(t)),
            Err(e) => {
                cx.models.report_used(&key, used.as_deref(), &e);
                for text in cx.models.take_notices() {
                    cx.note(text).await;
                }
                if matches!(e, ProviderError::QuotaExhausted { .. } | ProviderError::Auth | ProviderError::RateLimited { .. }) {
                    stop = Some(e.to_string());
                    break;
                }
                store_error(&cx, &job, idx as i64, &e.to_string())
            }
        };
        if let Err(e) = stored {
            stop = Some(format!("could not store a result: {e}"));
            break;
        }
    }
    if registration.cancelled() {
        conclude(&cx, &job.id, "cancelled", None, totals, true).await;
    } else if let Some(message) = stop {
        conclude(&cx, &job.id, "failed", Some(&clip(&message)), totals, true).await;
    } else {
        conclude(&cx, &job.id, "ended", None, totals, true).await;
    }
}
