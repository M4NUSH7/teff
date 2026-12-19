//! `/batch` end to end through the engine: a fake `BatchApi`, a scripted provider, a temporary database.

use crate::commands_common;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::batch::request::{BATCH_SYSTEM, build_requests};
use teff_core::batch::store::{self, Item, Job};
use teff_core::batch::{ApiFactory, BatchApi, BatchCommand, keyed_factory};
use teff_core::config::cache::CachePolicy;
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, Op, Role, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, Step, engine_with};
use teff_provider::batch::{
    BatchError, BatchHandle, BatchReply, BatchRequest, BatchResult, BatchState, BatchSupport, Shape, parse_support,
};
use teff_provider::fallback::ModelKey;
use teff_provider::{
    CacheBoundary, Capabilities, EventStream, ModelEntry, Part, Provider, ProviderEntry, ProviderError, Secret,
    StopReason, StreamEvent, Usage, WireFormat,
};
use teff_store::{Db, new_id, now_ms, rows};

const MARKER: &str = "RESULT-MARKER-7f3a";

// ---- doubles ----

fn usage(input: u64, output: u64, cache_read: u64) -> Usage {
    Usage { input, output, cache_read, cache_write: 0, reasoning: 0, cost_usd: None, response_id: None, cache_write_known: true }
}

/// The fake price: what `TestModels::price` charges before any discount.
fn price_of(u: &Usage) -> f64 {
    u.input as f64 * 1e-6 + u.output as f64 * 2e-6 + u.cache_read as f64 * 1e-7 + u.cache_write as f64 * 1e-6
}

fn model_entry(max_output: u64) -> ModelEntry {
    ModelEntry {
        id: "scripted-1".into(),
        format: WireFormat::ChatCompletions,
        base_url: None,
        context: 100_000,
        max_output,
        price: None,
        caps: Capabilities { image_input: false, tools: true, parallel_tools: true, reasoning: false, cache_breakpoints: false },
    }
}

struct TestModels {
    provider: Arc<dyn Provider>,
    max_output: u64,
    reports: Mutex<Vec<ProviderError>>,
}

impl TestModels {
    fn new(provider: Arc<dyn Provider>) -> Arc<Self> {
        Arc::new(TestModels { provider, max_output: 4096, reports: Mutex::new(Vec::new()) })
    }

    fn reports(&self) -> Vec<ProviderError> {
        self.reports.lock().unwrap().clone()
    }
}

impl Models for TestModels {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        Ok(Picked {
            provider: self.provider.clone(),
            key: ModelKey { provider: "scripted".into(), model: "scripted-1".into() },
            entry: model_entry(self.max_output),
            effort: None,
        })
    }

    fn report(&self, _key: &ModelKey, err: &ProviderError) {
        self.reports.lock().unwrap().push(err.clone());
    }

    fn price(&self, _key: &ModelKey, u: &Usage) -> Option<f64> {
        u.cost_usd.or_else(|| Some(price_of(u)))
    }
}

struct FakeApi {
    support: BatchSupport,
    submit_error: Mutex<Option<BatchError>>,
    polls: Mutex<VecDeque<Result<BatchState, BatchError>>>,
    results: Mutex<Vec<BatchResult>>,
    submitted: Mutex<Vec<Vec<BatchRequest>>>,
    poll_calls: AtomicUsize,
    fetch_calls: AtomicUsize,
    cancel_calls: AtomicUsize,
    submit_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    fetch_barrier: Mutex<Option<Arc<tokio::sync::Barrier>>>,
}

fn fake(discount: f64) -> Arc<FakeApi> {
    Arc::new(FakeApi {
        support: BatchSupport { shape: Shape::MessagesBatch, discount, window_hours: 24, max_requests: 1000 },
        submit_error: Mutex::new(None),
        polls: Mutex::new(VecDeque::new()),
        results: Mutex::new(Vec::new()),
        submitted: Mutex::new(Vec::new()),
        poll_calls: AtomicUsize::new(0),
        fetch_calls: AtomicUsize::new(0),
        cancel_calls: AtomicUsize::new(0),
        submit_gate: Mutex::new(None),
        fetch_barrier: Mutex::new(None),
    })
}

impl FakeApi {
    fn script_polls(&self, polls: Vec<Result<BatchState, BatchError>>) {
        self.polls.lock().unwrap().extend(polls);
    }

    fn script_results(&self, results: Vec<BatchResult>) {
        *self.results.lock().unwrap() = results;
    }

    fn calls(&self) -> (usize, usize, usize) {
        (
            self.poll_calls.load(Ordering::SeqCst),
            self.fetch_calls.load(Ordering::SeqCst),
            self.cancel_calls.load(Ordering::SeqCst),
        )
    }
}

impl BatchApi for FakeApi {
    fn submit<'a>(&'a self, r: &'a [BatchRequest]) -> BoxFuture<'a, Result<BatchHandle, BatchError>> {
        Box::pin(async move {
            self.submitted.lock().unwrap().push(r.to_vec());
            let gate = self.submit_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if let Some(e) = self.submit_error.lock().unwrap().take() {
                return Err(e);
            }
            Ok(BatchHandle { remote_id: "remote-1".into(), shape: self.support.shape, count: r.len() as u32 })
        })
    }

    fn poll<'a>(&'a self, _h: &'a BatchHandle) -> BoxFuture<'a, Result<BatchState, BatchError>> {
        Box::pin(async move {
            self.poll_calls.fetch_add(1, Ordering::SeqCst);
            self.polls.lock().unwrap().pop_front().unwrap_or(Ok(BatchState::InProgress { done: 0, total: 0 }))
        })
    }

    fn fetch<'a>(&'a self, _h: &'a BatchHandle) -> BoxFuture<'a, Result<Vec<BatchResult>, BatchError>> {
        Box::pin(async move {
            self.fetch_calls.fetch_add(1, Ordering::SeqCst);
            let barrier = self.fetch_barrier.lock().unwrap().clone();
            if let Some(barrier) = barrier {
                barrier.wait().await;
            }
            Ok(self.results.lock().unwrap().clone())
        })
    }

    fn cancel<'a>(&'a self, _h: &'a BatchHandle) -> BoxFuture<'a, Result<(), BatchError>> {
        Box::pin(async move {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }

    fn support(&self) -> BatchSupport {
        self.support.clone()
    }
}

fn answer(idx: usize, text: &str, u: Usage) -> BatchResult {
    BatchResult {
        custom_id: format!("t{idx}"),
        outcome: Ok(BatchReply { text: text.into(), usage: u, model_served: Some("scripted-1".into()) }),
    }
}

fn reply(text: &str, u: Usage) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(text.into()),
        StreamEvent::Usage(u),
        StreamEvent::Done { stop: StopReason::EndTurn, model_served: Some("scripted-1".into()) },
    ]
}

/// A provider whose second request waits until the test lets it go.
#[derive(Default)]
struct Gated {
    calls: AtomicUsize,
    gate: tokio::sync::Notify,
}

impl Provider for Gated {
    fn id(&self) -> &str {
        "gated"
    }

    fn stream<'a>(&'a self, _req: &'a teff_provider::ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 1 {
                self.gate.notified().await;
            }
            let events = reply("gated answer", usage(10, 5, 0));
            Ok(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))) as EventStream)
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

// ---- harness ----

fn open_session(
    env: &Env,
    models: Arc<TestModels>,
    api: Option<Arc<FakeApi>>,
    poll: Duration,
) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        let batch = b.get::<BatchCommand>().expect("batch is installed");
        batch.set_poll(poll);
        let factory: ApiFactory = match api {
            Some(api) => Arc::new(move |_, _| Some(api.clone() as Arc<dyn BatchApi>)),
            None => Arc::new(|_, _| None),
        };
        batch.set_factory(factory);
    })
}

const FAST: Duration = Duration::from_millis(10);
const NEVER: Duration = Duration::from_secs(3600);

fn write_tasks(env: &Env, text: &str) {
    std::fs::write(env.root.join("tasks.txt"), text).unwrap();
}

fn text_of(e: &Event) -> Option<&str> {
    match e {
        Event::Text { text, .. } => Some(text),
        Event::Error { message } => Some(message),
        _ => None,
    }
}

/// Sends `/batch args` and reads events up to the first text or error `stop` accepts.
async fn go(front: &mut FrontEnd, args: &str, stop: impl Fn(&str) -> bool) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand { name: "batch".into(), args: args.into() })
        .await
        .unwrap();
    until(front, |e| text_of(e).is_some_and(&stop)).await
}

async fn more(front: &mut FrontEnd, stop: impl Fn(&str) -> bool) -> Vec<Event> {
    until(front, |e| text_of(e).is_some_and(&stop)).await
}

fn id8_of(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(text_of)
        .find(|t| t.starts_with("batch "))
        .and_then(|t| t.split_whitespace().nth(1))
        .map(|id| id.trim_end_matches(':').to_string())
        .expect("a line naming the batch")
}

fn folder(env: &Env) -> PathBuf {
    env.paths().state().to_path_buf()
}

fn all_jobs(db: &Db) -> Vec<Job> {
    store::newest(db, 50).unwrap()
}

fn job_of(db: &Db, id8: &str) -> Job {
    let mut found = store::with_prefix(db, id8, 5).unwrap();
    assert_eq!(found.len(), 1, "{id8}");
    found.remove(0)
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..500 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn idle_models() -> Arc<TestModels> {
    TestModels::new(Arc::new(ScriptedProvider::new(vec![])))
}

fn job_row(id: &str, created_ms: i64, mode: &str, state: &str) -> Job {
    Job {
        id: id.into(),
        session_id: None,
        created_ms,
        finished_ms: None,
        mode: mode.into(),
        provider: "scripted".into(),
        model: "scripted-1".into(),
        remote_id: (mode == "remote").then(|| "remote-1".to_string()),
        shape: (mode == "remote").then(|| "messages_batch".to_string()),
        state: state.into(),
        total: 2,
        done: 0,
        failed: 0,
        discount: 0.25,
        cost_usd: None,
        saved_usd: None,
        source: "tasks.txt".into(),
        report_path: None,
        error: None,
    }
}

fn insert_row(db: &Db, job: &Job) {
    let items: Vec<Item> = (0..job.total as usize)
        .map(|i| Item::pending(&job.id, i, format!("t{i}"), format!("Task {i}"), "0".repeat(64)))
        .collect();
    store::insert_job(db, job, &items).unwrap();
}

/// A remote batch of three tasks run to its end; the fake price is applied with `discount`.
struct Remote {
    env: Env,
    api: Arc<FakeApi>,
    front: FrontEnd,
    handle: SessionHandle,
    session: SessionId,
    id8: String,
    seen: Vec<Event>,
}

async fn remote_run() -> Remote {
    let env = Env::new();
    let api = fake(0.25);
    api.script_polls(vec![Ok(BatchState::InProgress { done: 1, total: 3 }), Ok(BatchState::Ended)]);
    let u = usage(1000, 200, 400);
    api.script_results(vec![
        answer(2, &format!("third {MARKER}"), u.clone()),
        answer(0, &format!("first {MARKER}"), u.clone()),
        answer(1, &format!("second {MARKER}"), u),
    ]);
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    let (session, _) = start(&mut front).await;
    write_tasks(&env, "@shared\nShared context line.\n---\nTask A\n---\nTask B\n---\nTask C\n");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" finished: ")).await;
    let id8 = id8_of(&seen);
    Remote { env, api, front, handle, session, id8, seen }
}

// ---- 3: requests ----

#[test]
fn requests_share_one_system_text_and_cap_the_reply() {
    let policy = CachePolicy { min_prefix_tokens: Some(0), ..CachePolicy::DEFAULT };
    let tasks: Vec<String> = ["alpha", "beta", "gamma"].map(String::from).to_vec();
    let reqs = build_requests("m", &model_entry(8192), None, &policy, Some("shared words"), &tasks);
    assert_eq!(reqs.len(), 3);
    let first = &reqs[0].request.system;
    assert_eq!(first, &vec![Part::Text(format!("{BATCH_SYSTEM}\n\nshared words"))]);
    for (i, r) in reqs.iter().enumerate() {
        assert_eq!(r.custom_id, format!("t{i}"));
        assert_eq!(&r.request.system, first, "byte-identical system text");
        assert_eq!(r.request.messages.len(), 1);
        assert_eq!(r.request.messages[0].parts, vec![Part::Text(tasks[i].clone())]);
        assert_eq!(r.request.model, "m");
        assert!(r.request.tools.is_empty());
        assert_eq!(r.request.max_output, Some(4096), "the cap is 4096 above it");
        assert!(r.request.cache.contains(&CacheBoundary::AfterSystem), "{:?}", r.request.cache);
    }
    let low = build_requests("m", &model_entry(1000), None, &policy, None, &tasks);
    assert_eq!(low[0].request.max_output, Some(1000), "the catalogue maximum when lower");
    assert_eq!(low[0].request.system, vec![Part::Text(BATCH_SYSTEM.to_string())]);
    let unknown = build_requests("m", &model_entry(0), None, &policy, None, &tasks);
    assert_eq!(unknown[0].request.max_output, Some(4096), "an unknown maximum gives the cap");
}

// ---- 4: mode ----

fn provider_with(id: &str, shape: Shape) -> (ProviderEntry, ModelEntry) {
    let format = match shape {
        Shape::ChatCompletionsFile => WireFormat::ChatCompletions,
        Shape::MessagesBatch => WireFormat::Messages,
    };
    let mut model = model_entry(1000);
    model.id = "batch-test-model".into();
    model.format = format;
    model.base_url = Some("https://batch.invalid/v1".into());
    let entry = ProviderEntry {
        id: id.into(),
        name: id.into(),
        base_url: "https://batch.invalid/v1".into(),
        key_env: Vec::new(),
        format,
        local: false,
        headers: BTreeMap::new(),
        models: vec![model.clone()],
    };
    (entry, model)
}

#[test]
fn a_provider_with_a_support_row_and_a_key_runs_remote() {
    let data = include_str!("../../../teff-provider/catalogue/batch.json");
    let rows = parse_support(data).unwrap();
    let (id, support) = rows.iter().next().expect("the data has a row");
    let (entry, model) = provider_with(id, support.shape);
    let keyed = keyed_factory(Arc::new(|_| Some(Secret::new("test-key"))));
    let unkeyed = keyed_factory(Arc::new(|_| None));
    let api = keyed(&entry, &model).expect("a row and a key give a batch API");
    assert_eq!(api.support(), *support, "the discount comes from the data");
    assert!(unkeyed(&entry, &model).is_none(), "a row without a key is sequential");
    let (other, other_model) = provider_with("no-batch-row", support.shape);
    assert!(keyed(&other, &other_model).is_none(), "no row is sequential");
}

#[tokio::test]
async fn the_stored_mode_follows_the_factory() {
    for (api, mode) in [(Some(fake(0.5)), "remote"), (None, "sequential")] {
        let env = Env::new();
        let provider = ScriptedProvider::new(vec![reply("ok", usage(1, 1, 0)), reply("ok", usage(1, 1, 0))]);
        let (mut front, handle) = open_session(&env, TestModels::new(Arc::new(provider)), api, NEVER);
        start(&mut front).await;
        write_tasks(&env, "A\n---\nB");
        let said = findings(&command(&mut front, "batch", "run tasks.txt").await);
        let db = env.db();
        let jobs = all_jobs(&db);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].mode, mode);
        if mode == "remote" {
            assert!(said[0].contains("2 tasks submitted to scripted, 50% off, results within 24 h; /batch status "), "{said:?}");
            assert_eq!(jobs[0].discount, 0.5);
        } else {
            assert!(said[0].contains("no batch API for scripted; running 2 tasks back to back with a shared cached prefix"), "{said:?}");
            assert_eq!(jobs[0].discount, 0.0);
        }
        assert_eq!(jobs[0].source, "tasks.txt");
        finish(front, handle).await;
    }
}

// ---- 5: remote happy path ----

#[tokio::test]
async fn a_remote_batch_is_submitted_once_polled_and_reported_in_order() {
    let r = remote_run().await;
    let line = findings(&r.seen).last().cloned().unwrap();
    assert!(
        line.starts_with(&format!("batch {} finished: 3 ok, 0 failed; report ", r.id8)) && line.ends_with("report.md"),
        "{line}"
    );
    assert!(findings(&r.seen)[0].contains("3 tasks submitted to scripted, 25% off, results within 24 h"));

    let submitted = r.api.submitted.lock().unwrap().clone();
    assert_eq!(submitted.len(), 1, "one submit");
    assert_eq!(submitted[0].iter().map(|q| q.custom_id.as_str()).collect::<Vec<_>>(), ["t0", "t1", "t2"]);
    assert!(submitted[0].iter().all(|q| q.request.system == submitted[0][0].request.system));
    let Part::Text(system) = &submitted[0][0].request.system[0] else { panic!("text system") };
    assert!(system.ends_with("Shared context line."), "{system}");
    let (polls, fetches, cancels) = r.api.calls();
    assert_eq!((polls, fetches, cancels), (2, 1, 0));

    let db = r.env.db();
    let job = job_of(&db, &r.id8);
    assert_eq!((job.state.as_str(), job.done, job.failed, job.total), ("ended", 3, 0, 3));
    assert_eq!(job.remote_id.as_deref(), Some("remote-1"));
    assert_eq!(job.shape.as_deref(), Some("messages_batch"));
    assert_eq!(job.discount, 0.25);
    let report = std::fs::read_to_string(job.report_path.as_deref().unwrap()).unwrap();
    let at = |needle: &str| report.find(needle).unwrap_or_else(|| panic!("{needle} in {report}"));
    assert!(at("## 1. Task A") < at("first") && at("first") < at("## 2. Task B"));
    assert!(at("## 2. Task B") < at("second") && at("second") < at("## 3. Task C") && at("## 3. Task C") < at("third"));

    // each usage row carries the discounted price; the job totals add up
    let u = usage(1000, 200, 400);
    let full = price_of(&u);
    let rows: Vec<(Option<f64>, Option<f64>, String, String)> = db
        .read(|c| {
            let mut stmt = c.prepare("SELECT cost_usd, cost_uncached_usd, role, session_id FROM usage_log WHERE role = 'batch'")?;
            let rows = stmt.query_map([], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(rows.len(), 3);
    for (cost, uncached, _, session) in &rows {
        assert!(near(cost.unwrap(), full * 0.75), "{cost:?} vs {}", full * 0.75);
        assert!(near(uncached.unwrap(), price_of(&usage(1400, 200, 0)) * 0.75));
        assert_eq!(session, &r.session.0);
    }
    assert!(near(job.cost_usd.unwrap(), 3.0 * full * 0.75));
    assert!(near(job.saved_usd.unwrap(), 3.0 * full * 0.25), "saved is price times the discount");
    let Remote { front, handle, .. } = r;
    finish(front, handle).await;
}

// ---- 6: remote failures ----

#[tokio::test]
async fn a_submit_error_fails_the_job_and_nothing_retries() {
    let env = Env::new();
    let api = fake(0.5);
    *api.submit_error.lock().unwrap() = Some(BatchError::TooMany { limit: 2 });
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB\n---\nC");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" failed: ")).await;
    let id8 = id8_of(&seen);
    assert!(errors(&seen)[0].contains("too many batch requests"), "{seen:?}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(api.submitted.lock().unwrap().len(), 1, "submit is never retried");
    assert_eq!(api.calls(), (0, 0, 0), "a failed submit is never polled");
    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!(job.state, "failed");
    assert!(job.error.as_deref().unwrap().contains("too many"), "{job:?}");
    assert!(job.finished_ms.is_some());
    finish(front, handle).await;
}

#[tokio::test]
async fn ten_poll_errors_in_a_row_fail_the_job() {
    let env = Env::new();
    let api = fake(0.5);
    api.script_polls((0..10).map(|_| Err(BatchError::Decode("no network".into()))).collect());
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" failed: ")).await;
    let id8 = id8_of(&seen);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(api.calls().0, 10, "the tenth error stops the polling");
    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!(job.state, "failed");
    assert!(job.error.as_deref().unwrap().contains("10 failed checks in a row"), "{job:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn one_transient_poll_error_does_not_fail_the_job() {
    let env = Env::new();
    let api = fake(0.5);
    api.script_polls(vec![Err(BatchError::Decode("blip".into())), Ok(BatchState::Ended)]);
    api.script_results(vec![answer(0, "a", usage(10, 5, 0)), answer(1, "b", usage(10, 5, 0))]);
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" finished: ") || t.contains(" failed: ")).await;
    assert!(findings(&seen).last().unwrap().contains("finished: 2 ok, 0 failed"), "{seen:?}");
    assert_eq!(api.calls(), (2, 1, 0));
    finish(front, handle).await;
}

// ---- 7: sequential ----

#[tokio::test]
async fn a_sequential_job_continues_past_an_item_error_and_reports_cache_reads() {
    let env = Env::new();
    let provider = ScriptedProvider::steps(vec![
        Step::Respond(reply("first answer", usage(100, 10, 0))),
        Step::Fail(ProviderError::BadRequest { message: "boom".into() }),
        Step::Respond(reply("third answer", usage(20, 10, 90))),
    ]);
    let (mut front, handle) = open_session(&env, TestModels::new(Arc::new(provider.clone())), None, FAST);
    start(&mut front).await;
    write_tasks(&env, "@shared\nPrefix.\n---\nOne\n---\nTwo\n---\nThree");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" finished: ")).await;
    let id8 = id8_of(&seen);
    assert!(findings(&seen)[0].contains("no batch API for scripted; running 3 tasks back to back"), "{seen:?}");
    assert!(findings(&seen).last().unwrap().contains("finished: 2 ok, 1 failed; report "), "{seen:?}");

    let requests = provider.requests();
    assert_eq!(requests.len(), 3, "one request per task");
    assert!(requests.iter().all(|q| q.system == requests[0].system), "the prefix is byte-identical");
    assert_eq!(requests[1].messages[0].parts, vec![Part::Text("Two".into())]);

    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!((job.state.as_str(), job.done, job.failed), ("ended", 2, 1));
    let items = store::items(&db, &job.id).unwrap();
    assert_eq!(items.iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["ok", "error", "ok"]);
    assert!(items[1].error.as_deref().unwrap().contains("boom"));
    let reads: Vec<i64> = db
        .read(|c| {
            let mut stmt = c.prepare("SELECT cache_read FROM usage_log WHERE role = 'batch' ORDER BY rowid")?;
            let rows = stmt.query_map([], |x| x.get(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(reads, vec![0, 90], "the later request reads the cached prefix");
    assert!(near(job.saved_usd.unwrap(), 0.0), "no discount without a batch API");
    let report = std::fs::read_to_string(job.report_path.as_deref().unwrap()).unwrap();
    assert!(report.contains("## 2. Two\n\nerror: bad request: boom"), "{report}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_quota_auth_or_rate_limit_error_stops_the_job_and_leaves_the_rest_pending() {
    for error in [
        ProviderError::QuotaExhausted { reset: None },
        ProviderError::Auth,
        ProviderError::RateLimited { reset: None },
    ] {
        let env = Env::new();
        let provider = ScriptedProvider::steps(vec![Step::Respond(reply("only", usage(10, 5, 0))), Step::Fail(error.clone())]);
        let models = TestModels::new(Arc::new(provider.clone()));
        let (mut front, handle) = open_session(&env, models.clone(), None, FAST);
        start(&mut front).await;
        write_tasks(&env, "A\n---\nB\n---\nC");
        let seen = go(&mut front, "run tasks.txt", |t| t.contains(" failed: ")).await;
        let id8 = id8_of(&seen);
        assert_eq!(provider.requests().len(), 2, "{error:?}: the third task is never sent");
        assert_eq!(models.reports(), vec![error.clone()], "the error reaches the fallback");
        let db = env.db();
        let job = job_of(&db, &id8);
        assert_eq!(job.state, "failed", "{error:?}");
        assert!(job.error.as_deref().unwrap().contains(&error.to_string()), "{job:?}");
        let items = store::items(&db, &job.id).unwrap();
        assert_eq!(items.iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["ok", "pending", "pending"]);
        finish(front, handle).await;
    }
}

// ---- 8: cancel ----

#[tokio::test]
async fn cancelling_a_remote_job_calls_the_api_once() {
    let env = Env::new();
    let api = fake(0.5);
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB\n---\nC");
    let id8 = id8_of(&command(&mut front, "batch", "run tasks.txt").await);
    eventually("the first poll", || api.calls().0 > 0).await;
    let said = command(&mut front, "batch", &format!("cancel {id8}")).await;
    assert!(findings(&said).iter().any(|t| t.contains("cancelled (0 ok, 0 failed, 3 not run)")), "{said:?}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let polls = api.calls().0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(api.calls(), (polls, 0, 1), "one cancel, then no more polling");
    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!(job.state, "cancelled");
    let items = store::items(&db, &job.id).unwrap();
    assert!(items.iter().all(|i| i.status == "cancelled"), "{items:?}");
    let again = command(&mut front, "batch", &format!("cancel {id8}")).await;
    assert!(findings(&again)[0].contains("already cancelled"), "{again:?}");
    assert_eq!(api.calls().2, 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn cancelling_a_remote_job_while_submit_is_in_flight_cancels_the_provider_batch_once() {
    let env = Env::new();
    let api = fake(0.5);
    let gate = Arc::new(tokio::sync::Notify::new());
    *api.submit_gate.lock().unwrap() = Some(gate.clone());
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB");
    let id8 = id8_of(&command(&mut front, "batch", "run tasks.txt").await);
    eventually("the submit", || !api.submitted.lock().unwrap().is_empty()).await;
    let said = command(&mut front, "batch", &format!("cancel {id8}")).await;
    assert!(findings(&said).iter().any(|t| t.contains("cancelled (0 ok, 0 failed, 2 not run)")), "{said:?}");
    assert_eq!(api.calls(), (0, 0, 0), "no handle yet, so nothing to cancel");
    gate.notify_one();
    eventually("the provider cancel", || api.calls().2 == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(api.calls(), (0, 0, 1), "one cancel, no polling, no fetch");
    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!((job.state.as_str(), job.remote_id.as_deref()), ("cancelled", Some("remote-1")));
    let items = store::items(&db, &job.id).unwrap();
    assert!(items.iter().all(|i| i.status == "cancelled"), "{items:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn cancelling_a_sequential_job_stops_before_the_next_item() {
    let env = Env::new();
    let gated = Arc::new(Gated::default());
    let (mut front, handle) = open_session(&env, TestModels::new(gated.clone()), None, FAST);
    start(&mut front).await;
    write_tasks(&env, "A\n---\nB\n---\nC");
    let id8 = id8_of(&command(&mut front, "batch", "run tasks.txt").await);
    eventually("the second request", || gated.calls.load(Ordering::SeqCst) == 2).await;
    let said = command(&mut front, "batch", &format!("cancel {id8}")).await;
    assert!(findings(&said)[0].contains("stopping before the next task"), "{said:?}");
    gated.gate.notify_one();
    let seen = more(&mut front, |t| t.contains(" cancelled (")).await;
    assert!(findings(&seen).last().unwrap().contains("cancelled (2 ok, 0 failed, 1 not run)"), "{seen:?}");
    assert_eq!(gated.calls.load(Ordering::SeqCst), 2, "the third request is never sent");
    let db = env.db();
    let job = job_of(&db, &id8);
    assert_eq!(job.state, "cancelled");
    let items = store::items(&db, &job.id).unwrap();
    assert_eq!(items.iter().map(|i| i.status.as_str()).collect::<Vec<_>>(), ["ok", "ok", "cancelled"]);
    finish(front, handle).await;
}

// ---- 9: resume ----

#[tokio::test]
async fn a_running_remote_job_is_collected_by_status_in_a_new_process_and_only_once() {
    let env = Env::new();
    let api = fake(0.25);
    api.script_polls(vec![Ok(BatchState::Ended)]);
    api.script_results(vec![answer(0, "alpha", usage(10, 5, 0)), answer(1, "beta", usage(10, 5, 0))]);
    let (mut front, handle) = open_session(&env, idle_models(), Some(api.clone()), NEVER);
    start(&mut front).await;
    let job = job_row(&format!("abcd1234{}", "0".repeat(24)), now_ms(), "remote", "running");
    insert_row(&env.db(), &job);

    let first = command(&mut front, "batch", "status abcd").await;
    assert!(findings(&first).iter().any(|t| t.starts_with("batch abcd1234 finished: 2 ok, 0 failed; report ")), "{first:?}");
    assert!(findings(&first).iter().any(|t| t.starts_with("batch abcd1234: ended, 2/2 done")), "{first:?}");
    assert_eq!(api.calls(), (1, 1, 0));
    let db = env.db();
    let stored = store::job(&db, &job.id).unwrap().unwrap();
    assert_eq!(stored.state, "ended");
    let report = std::fs::read(stored.report_path.as_deref().unwrap()).unwrap();

    let second = command(&mut front, "batch", "status abcd").await;
    assert!(findings(&second).iter().all(|t| !t.contains("finished")), "{second:?}");
    assert_eq!(api.calls(), (1, 1, 0), "an ended job is never polled or fetched again");
    assert_eq!(std::fs::read(stored.report_path.as_deref().unwrap()).unwrap(), report);
    finish(front, handle).await;
}

#[tokio::test]
async fn two_command_objects_collecting_one_ended_job_store_each_result_and_its_usage_once() {
    let env = Env::new();
    let api = fake(0.25);
    api.script_polls(vec![Ok(BatchState::Ended), Ok(BatchState::Ended)]);
    api.script_results(vec![answer(0, "alpha", usage(10, 5, 0)), answer(1, "beta", usage(10, 5, 0))]);
    *api.fetch_barrier.lock().unwrap() = Some(Arc::new(tokio::sync::Barrier::new(2)));
    let (mut one, handle_one) = open_session(&env, idle_models(), Some(api.clone()), NEVER);
    let (mut two, handle_two) = open_session(&env, idle_models(), Some(api.clone()), NEVER);
    let (session, _) = start(&mut one).await;
    start(&mut two).await;
    let mut job = job_row(&format!("abcd1234{}", "0".repeat(24)), now_ms(), "remote", "running");
    job.session_id = Some(session.0.clone());
    insert_row(&env.db(), &job);

    let (a, b) = tokio::join!(command(&mut one, "batch", "status abcd"), command(&mut two, "batch", "status abcd"));
    assert_eq!(api.calls().1, 2, "both collectors fetched: {a:?} {b:?}");
    let finished = |events: &[Event]| findings(events).iter().filter(|t| t.contains(" finished: ")).count();
    assert_eq!(finished(&a) + finished(&b), 1, "one collector concludes: {a:?} {b:?}");
    let db = env.db();
    let stored = store::job(&db, &job.id).unwrap().unwrap();
    assert_eq!((stored.state.as_str(), stored.done, stored.failed), ("ended", 2, 0));
    let items = store::items(&db, &job.id).unwrap();
    assert!(items.iter().all(|i| i.status == "ok"), "{items:?}");
    let usages: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM usage_log WHERE role = 'batch'", [], |r| r.get(0))?)).unwrap();
    assert_eq!(usages, 2, "one usage row per result");
    finish(one, handle_one).await;
    finish(two, handle_two).await;
}

#[tokio::test]
async fn a_running_sequential_job_of_a_dead_process_becomes_failed_interrupted() {
    let env = Env::new();
    let (mut front, handle) = open_session(&env, idle_models(), None, NEVER);
    start(&mut front).await;
    let job = job_row(&format!("beef5678{}", "0".repeat(24)), now_ms(), "sequential", "running");
    insert_row(&env.db(), &job);
    let said = command(&mut front, "batch", "status beef").await;
    assert!(errors(&said).iter().any(|e| e.contains("interrupted")), "{said:?}");
    let db = env.db();
    let stored = store::job(&db, &job.id).unwrap().unwrap();
    assert_eq!((stored.state.as_str(), stored.error.as_deref()), ("failed", Some("interrupted")));
    let items = store::items(&db, &job.id).unwrap();
    assert!(items.iter().all(|i| i.status == "pending"), "{items:?}");
    finish(front, handle).await;
}

// ---- 10: budget ----

fn ledger(db: &Db, session: &SessionId, kind: &str, amount: f64) {
    let (session, kind) = (session.0.clone(), kind.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO budget_ledger (id, session_id, kind, amount_usd, spent_usd, created_at) VALUES (?1, ?2, ?3, ?4, 0, ?5)",
            (new_id(), session, kind, amount, now_ms()),
        )?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn a_paused_or_spent_budget_refuses_to_start_and_stores_nothing() {
    for spent in [false, true] {
        let env = Env::new();
        let provider = ScriptedProvider::new(vec![reply("never", usage(1, 1, 0))]);
        let api = fake(0.5);
        let (mut front, handle) = open_session(&env, TestModels::new(Arc::new(provider.clone())), Some(api.clone()), FAST);
        let (session, _) = start(&mut front).await;
        let db = env.db();
        if spent {
            ledger(&db, &session, "limit", 1.0);
            let id = session.0.clone();
            db.write(move |tx| {
                rows::insert_usage(
                    tx,
                    &rows::Usage {
                        id: new_id(),
                        session_id: id,
                        provider: "scripted".into(),
                        model_requested: "scripted-1".into(),
                        cost_usd: Some(2.0),
                        created_at: now_ms(),
                        ..rows::Usage::default()
                    },
                )
            })
            .unwrap();
        } else {
            ledger(&db, &session, "pause", 0.0);
        }
        write_tasks(&env, "A\n---\nB");
        let said = command(&mut front, "batch", "run tasks.txt").await;
        let refusal = errors(&said);
        assert_eq!(refusal.len(), 1, "{said:?}");
        assert!(refusal[0].contains(if spent { "budget is spent" } else { "budget is paused" }), "{refusal:?}");
        assert!(refusal[0].contains("no batch was started"));
        assert!(all_jobs(&db).is_empty(), "no job row");
        let items: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM batch_items", [], |r| r.get(0))?)).unwrap();
        assert_eq!(items, 0);
        assert!(provider.requests().is_empty() && api.submitted.lock().unwrap().is_empty());
        finish(front, handle).await;
    }
}

// ---- 11: subcommands ----

#[tokio::test]
async fn the_subcommands_list_find_and_complain() {
    let env = Env::new();
    let (mut front, handle) = open_session(&env, idle_models(), None, NEVER);
    start(&mut front).await;
    let db = env.db();
    let pad = "0".repeat(24);
    let mut oldest = job_row(&format!("aaaa1111{pad}"), 1_000, "remote", "ended");
    oldest.done = 2;
    let mut middle = job_row(&format!("cccc2222{pad}"), 2_000, "sequential", "failed");
    middle.done = 1;
    let twin = job_row(&format!("cccc3333{pad}"), 3_000, "sequential", "cancelled");
    let newest = job_row(&format!("dddd4444{pad}"), 4_000, "remote", "ended");
    for job in [&oldest, &middle, &twin, &newest] {
        insert_row(&db, job);
    }

    let list = findings(&command(&mut front, "batch", "list").await);
    assert_eq!(
        list,
        vec![
            "dddd4444 ended 0/2 scripted/scripted-1 remote",
            "cccc3333 cancelled 0/2 scripted/scripted-1 sequential",
            "cccc2222 failed 1/2 scripted/scripted-1 sequential",
            "aaaa1111 ended 2/2 scripted/scripted-1 remote",
        ]
    );

    let by_prefix = findings(&command(&mut front, "batch", "status aaaa").await);
    assert!(by_prefix[0].starts_with("batch aaaa1111: ended, 2/2 done, 0 failed, remote, scripted/scripted-1"), "{by_prefix:?}");
    let newest_line = findings(&command(&mut front, "batch", "status").await);
    assert!(newest_line[0].starts_with("batch dddd4444:"), "{newest_line:?}");

    let ambiguous = errors(&command(&mut front, "batch", "status cccc").await);
    assert!(ambiguous[0].contains("fits several batches") && ambiguous[0].contains("cccc2222") && ambiguous[0].contains("cccc3333"), "{ambiguous:?}");
    let unique = findings(&command(&mut front, "batch", "status cccc3").await);
    assert!(unique[0].starts_with("batch cccc3333: cancelled"), "{unique:?}");
    let unknown = errors(&command(&mut front, "batch", "status ffff").await);
    assert!(unknown[0].contains("no batch with id `ffff`"), "{unknown:?}");
    let short = errors(&command(&mut front, "batch", "status aa").await);
    assert!(short[0].contains("at least 4"), "{short:?}");
    let not_hex = errors(&command(&mut front, "batch", "cancel zzzzzz").await);
    assert!(not_hex[0].contains("not a batch id"), "{not_hex:?}");
    let missing = errors(&command(&mut front, "batch", "collect").await);
    assert!(missing[0].starts_with("usage: /batch"), "{missing:?}");

    for bad in ["", "run"] {
        let said = errors(&command(&mut front, "batch", bad).await);
        assert_eq!(said.len(), 1, "{bad:?}");
        assert!(said[0].starts_with("usage: /batch run"), "{said:?}");
    }
    let said = errors(&command(&mut front, "batch", "frobnicate").await);
    assert_eq!(said, ["/batch does not take \"frobnicate\". It takes: run, status, collect, cancel, list."]);
    let missing_file = errors(&command(&mut front, "batch", "run nothing-here.txt").await);
    assert!(missing_file[0].contains("cannot read nothing-here.txt"), "{missing_file:?}");
    write_tasks(&env, "---\n---\n");
    let empty = errors(&command(&mut front, "batch", "run tasks.txt").await);
    assert!(empty[0].contains("no tasks"), "{empty:?}");
    assert_eq!(all_jobs(&db).len(), 4, "a refused run stores nothing");
    finish(front, handle).await;
}

// ---- 12: report ----

#[tokio::test]
async fn a_second_collect_rewrites_the_same_bytes_and_the_transcript_has_no_results() {
    let mut r = remote_run().await;
    let db = r.env.db();
    let job = job_of(&db, &r.id8);
    let path = PathBuf::from(job.report_path.clone().unwrap());
    let expected = folder(&r.env).join("batches").join(&r.id8).join("report.md");
    assert_eq!(std::fs::canonicalize(&path).unwrap(), std::fs::canonicalize(&expected).unwrap());
    let before = std::fs::read(&path).unwrap();
    assert!(String::from_utf8_lossy(&before).contains(MARKER));

    let again = command(&mut r.front, "batch", &format!("collect {}", r.id8)).await;
    assert!(findings(&again).iter().any(|t| t.starts_with(&format!("batch {}: report ", r.id8))), "{again:?}");
    assert_eq!(std::fs::read(&path).unwrap(), before, "the same bytes");
    let (_, fetches, _) = r.api.calls();
    assert_eq!(fetches, 1, "collect of an ended job never fetches");
    r.seen.extend(again);
    for event in &r.seen {
        assert!(!format!("{event:?}").contains(MARKER), "a result reached the transcript: {event:?}");
    }
    let Remote { front, handle, .. } = r;
    finish(front, handle).await;
}

// ---- 13: no results outside the report ----

fn dump_tables(db: &Db) -> String {
    db.read(|c| {
        let names: Vec<String> = {
            let mut stmt = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?;
            stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
        };
        let mut out = String::new();
        for name in names {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{name}\""))?;
            let columns = stmt.column_count();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                for i in 0..columns {
                    match row.get::<_, rusqlite::types::Value>(i)? {
                        rusqlite::types::Value::Text(s) => out.push_str(&s),
                        rusqlite::types::Value::Blob(b) => out.push_str(&String::from_utf8_lossy(&b)),
                        _ => {}
                    }
                    out.push('\n');
                }
            }
        }
        Ok(out)
    })
    .unwrap()
}

/// Every file under `dir` except the blob store and the reports, which hold the results.
fn files_outside_results(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = entry.file_name();
            if name != "blobs" && name != "batches" {
                files_outside_results(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

#[tokio::test]
async fn results_live_only_in_blobs_and_the_report() {
    let env = Env::new();
    let provider = ScriptedProvider::new(vec![
        reply(&format!("one {MARKER}"), usage(10, 5, 0)),
        reply(&format!("two {MARKER}"), usage(10, 5, 0)),
    ]);
    let (mut front, handle) = open_session(&env, TestModels::new(Arc::new(provider)), None, FAST);
    start(&mut front).await;
    // the model also answers a normal prompt; this one must not be affected by the batch
    write_tasks(&env, "Question one\n---\nQuestion two");
    let seen = go(&mut front, "run tasks.txt", |t| t.contains(" finished: ")).await;
    let id8 = id8_of(&seen);
    let status = command(&mut front, "batch", "status").await;
    let listed = command(&mut front, "batch", "list").await;
    for event in seen.iter().chain(&status).chain(&listed) {
        assert!(!format!("{event:?}").contains(MARKER), "{event:?}");
    }
    let db = env.db();
    let tables = dump_tables(&db);
    assert!(!tables.contains(MARKER), "a result text is in a table");
    assert!(tables.contains("Question one"), "the title of a task is the only text of it in a column");
    let mut files = Vec::new();
    files_outside_results(&env.home(), &mut files);
    for file in files {
        let bytes = std::fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(MARKER), "{}", file.display());
    }
    let job = job_of(&db, &id8);
    assert!(std::fs::read_to_string(job.report_path.unwrap()).unwrap().contains(MARKER), "the report has them");
    finish(front, handle).await;
}
