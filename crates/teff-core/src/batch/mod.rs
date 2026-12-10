//! `/batch`: a file of independent tasks as one provider batch or back to back, one report (ADR 0017).

pub mod input;
pub mod report;
pub mod request;
pub mod run;
pub mod store;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_provider::batch::{
    BatchClient, BatchError, BatchHandle, BatchRequest, BatchResult, BatchState, BatchSupport, support_for,
};
use teff_provider::{ModelEntry, ProviderEntry, Registry as ProviderRegistry, Secret};
use teff_store::{TeffHome, blobs, new_id, now_ms};

use crate::commands::{self, Command, CommandSpec};
use crate::config::Settings;
use crate::engine::{CommandCx, EngineBuilder};
use crate::lifecycle::budget;
use crate::protocol::{Role, SessionId};
use crate::providers;
use crate::session::Prepared;
use run::{Ctx, Live, POLL_SECS};
use store::{Item, Job};

/// The provider side of a batch; `BatchClient` implements it and tests inject fakes.
pub trait BatchApi: Send + Sync {
    fn submit<'a>(&'a self, r: &'a [BatchRequest]) -> BoxFuture<'a, Result<BatchHandle, BatchError>>;
    fn poll<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<BatchState, BatchError>>;
    fn fetch<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<Vec<BatchResult>, BatchError>>;
    fn cancel<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<(), BatchError>>;
    fn support(&self) -> BatchSupport;
}

impl BatchApi for BatchClient {
    fn submit<'a>(&'a self, r: &'a [BatchRequest]) -> BoxFuture<'a, Result<BatchHandle, BatchError>> {
        Box::pin(BatchClient::submit(self, r))
    }

    fn poll<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<BatchState, BatchError>> {
        Box::pin(BatchClient::poll(self, h))
    }

    fn fetch<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<Vec<BatchResult>, BatchError>> {
        Box::pin(BatchClient::fetch(self, h))
    }

    fn cancel<'a>(&'a self, h: &'a BatchHandle) -> BoxFuture<'a, Result<(), BatchError>> {
        Box::pin(BatchClient::cancel(self, h))
    }

    fn support(&self) -> BatchSupport {
        BatchClient::support(self).clone()
    }
}

/// `Some` only when the provider can run batches and the call is allowed: `remote` mode.
pub type ApiFactory = Arc<dyn Fn(&ProviderEntry, &ModelEntry) -> Option<Arc<dyn BatchApi>> + Send + Sync>;
pub type KeyLookup = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

/// The factory over `keys`: a client when `batch.json` has a row for the provider and a key resolves.
pub fn keyed_factory(keys: KeyLookup) -> ApiFactory {
    Arc::new(move |entry, model| {
        support_for(&entry.id)?;
        let key = keys(entry)?;
        let client = BatchClient::new(entry.clone(), Some(key), model).ok()?;
        Some(Arc::new(client) as Arc<dyn BatchApi>)
    })
}

/// The production factory: keys from the environment, then the keychain.
pub fn default_factory() -> ApiFactory {
    keyed_factory(Arc::new(|entry| teff_provider::keys::lookup(&entry.id, &entry.key_env).map(|(secret, _)| secret)))
}

const USAGE: &str = "usage: /batch run <file> | status [id] | collect <id> | cancel <id> | list";
const LIST_LIMIT: usize = 10;
const MIN_ID_CHARS: usize = 4;

pub struct BatchCommand {
    spec: CommandSpec,
    home: TeffHome,
    factory: RwLock<ApiFactory>,
    poll: Mutex<Duration>,
    live: Arc<Live>,
}

impl BatchCommand {
    pub fn new(home: TeffHome) -> Self {
        BatchCommand {
            spec: CommandSpec::new("batch", "Run a file of independent tasks as one batch", "/batch run|status|collect|cancel|list")
                .with_args(&["run", "status", "collect", "cancel", "list"]),
            home,
            factory: RwLock::new(default_factory()),
            poll: Mutex::new(Duration::from_secs(POLL_SECS)),
            live: Arc::new(Live::default()),
        }
    }

    /// Replaces the factory (tests inject a fake `BatchApi`).
    pub fn set_factory(&self, factory: ApiFactory) {
        *self.factory.write().unwrap_or_else(|p| p.into_inner()) = factory;
    }

    /// Replaces the poll interval (tests use milliseconds).
    pub fn set_poll(&self, every: Duration) {
        *self.poll.lock().unwrap_or_else(|p| p.into_inner()) = every;
    }

    fn factory(&self) -> ApiFactory {
        self.factory.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn env(&self, cx: &CommandCx<'_>) -> Env {
        Env {
            ctx: Ctx {
                db: cx.db().clone(),
                models: cx.models().clone(),
                events: cx.events().clone(),
                folder: cx.folder().to_path_buf(),
                poll: *self.poll.lock().unwrap_or_else(|p| p.into_inner()),
                live: self.live.clone(),
            },
            session: cx.session().clone(),
            root: cx.root().to_path_buf(),
            settings: cx.settings().clone(),
        }
    }

    /// The provider's entry in the registry as `teff` runs it.
    fn registry_entry(&self, env: &Env, provider: &str) -> Option<ProviderEntry> {
        ProviderRegistry::load(&self.home.cache(), &providers::provider_settings(&env.settings.config))
            .ok()
            .and_then(|registry| registry.provider(provider).cloned())
    }

    /// The batch API for a stored job; `None` when the provider has no batch row or no key.
    fn api_for(&self, env: &Env, job: &Job) -> Option<Arc<dyn BatchApi>> {
        let entry = self.registry_entry(env, &job.provider).unwrap_or_else(|| bare_entry(&job.provider, None));
        let model = entry.model_or_default(&job.model);
        (self.factory())(&entry, &model)
    }

    async fn start(&self, env: &Env, arg: &str) {
        let ctx = &env.ctx;
        let arg = arg.trim().trim_matches('"');
        if arg.is_empty() {
            return ctx.warn(USAGE.to_string()).await;
        }
        let file = match read_tasks(&env.root, arg) {
            Ok(file) => file,
            Err(e) => return ctx.warn(e).await,
        };
        match budget::state(&ctx.db, &env.session, &env.settings) {
            Ok(b) if b.paused => return ctx.warn("the session budget is paused; no batch was started".into()).await,
            Ok(b) if b.limit_usd.is_some_and(|limit| b.spent_usd >= limit) => {
                let limit = b.limit_usd.unwrap_or_default();
                return ctx
                    .warn(format!("the session budget is spent (${:.2} of ${limit:.2}); no batch was started", b.spent_usd))
                    .await;
            }
            Ok(_) => {}
            Err(e) => return ctx.warn(format!("cannot read the session budget: {e}")).await,
        }
        let picked = match ctx.models.pick(Role::Worker) {
            Ok(picked) => picked,
            Err(crate::models::PickError::NoModel { hint, .. }) => return ctx.warn(hint).await,
            Err(crate::models::PickError::Exhausted { .. }) => {
                return ctx.warn("every worker model is exhausted; no batch was started".into()).await;
            }
        };
        let entry = self
            .registry_entry(env, &picked.key.provider)
            .unwrap_or_else(|| bare_entry(&picked.key.provider, Some(picked.entry.clone())));
        let api = (self.factory())(&entry, &picked.entry);
        let discount = api.as_ref().map_or(0.0, |a| a.support().discount);
        let policy = ctx.models.cache_policy(Role::Worker);
        let reqs = request::build_requests(&picked.key.model, &picked.entry, picked.effort, &policy, file.shared.as_deref(), &file.tasks);
        let id = job_id();
        let mut items = Vec::with_capacity(file.tasks.len());
        for (idx, task) in file.tasks.iter().enumerate() {
            let sha = match blobs::put(&ctx.db, &ctx.folder, task.as_bytes()) {
                Ok(sha) => sha,
                Err(e) => return ctx.warn(format!("cannot store the tasks: {e}")).await,
            };
            items.push(Item::pending(&id, idx, request::custom_id(idx), input::title(task), sha));
        }
        let job = Job {
            id,
            session_id: Some(env.session.0.clone()),
            created_ms: now_ms(),
            finished_ms: None,
            mode: if api.is_some() { "remote" } else { "sequential" }.into(),
            provider: picked.key.provider.clone(),
            model: picked.key.model.clone(),
            remote_id: None,
            shape: None,
            state: "running".into(),
            total: items.len() as i64,
            done: 0,
            failed: 0,
            discount,
            cost_usd: None,
            saved_usd: None,
            source: arg.to_string(),
            report_path: None,
            error: None,
        };
        if let Err(e) = store::insert_job(&ctx.db, &job, &items) {
            return ctx.warn(format!("cannot store the batch: {e}")).await;
        }
        let registration = ctx.live.register(&job.id);
        let (short, n) = (job.short().to_string(), items.len());
        match api {
            Some(api) => {
                let support = api.support();
                ctx.note(format!(
                    "batch {short}: {n} tasks submitted to {}, {}% off, results within {} h; /batch status {short}",
                    job.provider,
                    (support.discount * 100.0).round() as u32,
                    support.window_hours
                ))
                .await;
                tokio::spawn(run::drive_remote(ctx.clone(), api, job, reqs, registration));
            }
            None => {
                ctx.note(format!(
                    "batch {short}: no batch API for {}; running {n} tasks back to back with a shared cached prefix",
                    job.provider
                ))
                .await;
                tokio::spawn(run::drive_sequential(ctx.clone(), picked.provider.clone(), job, reqs, registration));
            }
        }
    }

    /// A job named by `arg`, or the newest one when `arg` is empty and `newest` is allowed.
    fn find(&self, env: &Env, arg: &str, newest: bool) -> Result<Job, String> {
        let db = &env.ctx.db;
        let text = arg.trim().to_ascii_lowercase();
        if text.is_empty() {
            if !newest {
                return Err(USAGE.to_string());
            }
            return match store::newest(db, 1) {
                Ok(mut jobs) if !jobs.is_empty() => Ok(jobs.remove(0)),
                Ok(_) => Err("no batches yet".into()),
                Err(e) => Err(format!("cannot read the batches: {e}")),
            };
        }
        if text.len() < MIN_ID_CHARS || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("`{text}` is not a batch id; use at least {MIN_ID_CHARS} hex characters"));
        }
        let mut jobs = store::with_prefix(db, &text, 6).map_err(|e| format!("cannot read the batches: {e}"))?;
        match jobs.len() {
            0 => Err(format!("no batch with id `{text}`")),
            1 => Ok(jobs.remove(0)),
            _ => {
                let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
                Err(format!("`{text}` fits several batches: {}", ids.join(", ")))
            }
        }
    }

    /// Polls and collects a remote job or marks an orphaned running one interrupted; true when it was open.
    async fn refresh(&self, env: &Env, job: &Job) -> bool {
        let ctx = &env.ctx;
        if !job.is_open() || ctx.live.is_live(&job.id) {
            return false;
        }
        if job.mode == "sequential" || run::handle_of(job).is_none() {
            run::mark_interrupted(ctx, &job.id).await;
            return true;
        }
        match self.api_for(env, job) {
            Some(api) => {
                if let Err(e) = run::check_remote(ctx, api.as_ref(), job).await {
                    ctx.warn(format!("batch {}: the check failed: {e}", job.short())).await;
                }
            }
            None => ctx.warn(format!("batch {}: no batch access for {}; is its key set?", job.short(), job.provider)).await,
        }
        true
    }

    async fn status(&self, env: &Env, arg: &str) {
        let ctx = &env.ctx;
        let job = match self.find(env, arg, true) {
            Ok(job) => job,
            Err(e) => return ctx.warn(e).await,
        };
        self.refresh(env, &job).await;
        let job = store::job(&ctx.db, &job.id).ok().flatten().unwrap_or(job);
        ctx.note(format!(
            "batch {}: {}, {}/{} done, {} failed, {}, {}/{}, cost {}, saved {}",
            job.short(),
            job.state,
            job.done,
            job.total,
            job.failed,
            job.mode,
            job.provider,
            job.model,
            report::usd(job.cost_usd),
            report::usd(job.saved_usd)
        ))
        .await;
        if let Some(error) = &job.error {
            ctx.note(format!("batch {}: {error}", job.short())).await;
        }
        if let Some(path) = &job.report_path {
            ctx.note(format!("batch {}: report {path}", job.short())).await;
        }
    }

    async fn collect(&self, env: &Env, arg: &str) {
        let ctx = &env.ctx;
        let job = match self.find(env, arg, false) {
            Ok(job) => job,
            Err(e) => return ctx.warn(e).await,
        };
        let was_open = self.refresh(env, &job).await;
        let Some(job) = store::job(&ctx.db, &job.id).ok().flatten() else { return };
        if job.is_open() {
            return ctx.note(format!("batch {}: still {}, {}/{} done", job.short(), job.state, job.done, job.total)).await;
        }
        if was_open && job.state == "ended" {
            return;
        }
        let has_results = store::items(&ctx.db, &job.id).is_ok_and(|items| items.iter().any(|i| i.status == "ok" || i.status == "error"));
        if !has_results {
            return ctx.note(format!("batch {}: {}, no results to report", job.short(), job.state)).await;
        }
        if let Some(path) = run::write_job_report(ctx, &job.id).await {
            ctx.note(format!("batch {}: report {}", job.short(), path.display())).await;
        }
    }

    async fn cancel(&self, env: &Env, arg: &str) {
        let ctx = &env.ctx;
        let job = match self.find(env, arg, false) {
            Ok(job) => job,
            Err(e) => return ctx.warn(e).await,
        };
        if !job.is_open() {
            return ctx.note(format!("batch {} is already {}", job.short(), job.state)).await;
        }
        if job.mode == "sequential" {
            if ctx.live.cancel(&job.id) {
                ctx.note(format!("batch {}: stopping before the next task", job.short())).await;
            } else {
                run::cancel_stored(ctx, &job).await;
            }
            return;
        }
        let api = if run::handle_of(&job).is_some() { self.api_for(env, &job) } else { None };
        if api.is_none() && run::handle_of(&job).is_some() {
            return ctx.warn(format!("batch {}: no batch access for {}; not cancelled", job.short(), job.provider)).await;
        }
        if let Err(e) = run::cancel_remote(ctx, api.as_deref(), &job).await {
            ctx.warn(format!("batch {}: the provider refused the cancel: {e}", job.short())).await;
        }
    }

    async fn list(&self, env: &Env) {
        let ctx = &env.ctx;
        match store::newest(&ctx.db, LIST_LIMIT) {
            Ok(jobs) if jobs.is_empty() => ctx.note("no batches yet".into()).await,
            Ok(jobs) => {
                for job in jobs {
                    ctx.note(format!("{} {} {}/{} {}/{} {}", job.short(), job.state, job.done, job.total, job.provider, job.model, job.mode)).await;
                }
            }
            Err(e) => ctx.warn(format!("cannot read the batches: {e}")).await,
        }
    }
}

struct Env {
    ctx: Ctx,
    session: SessionId,
    root: PathBuf,
    settings: Arc<Settings>,
}

/// A registry entry for a provider the registry lacks (a test double); it has no batch row.
fn bare_entry(provider: &str, model: Option<ModelEntry>) -> ProviderEntry {
    ProviderEntry {
        id: provider.to_string(),
        name: provider.to_string(),
        base_url: String::new(),
        key_env: Vec::new(),
        format: model.as_ref().map_or(teff_provider::WireFormat::ChatCompletions, |m| m.format),
        local: false,
        headers: BTreeMap::new(),
        models: model.into_iter().collect(),
    }
}

/// A job id whose first eight characters are random, so `<id8>` tells jobs apart.
fn job_id() -> String {
    let raw = new_id();
    format!("{}{}", &raw[17..], &raw[..17])
}

/// Reads and parses the task file named by `arg`, relative to the project root.
fn read_tasks(root: &Path, arg: &str) -> Result<input::TaskFile, String> {
    let path = root.join(arg);
    let meta = std::fs::metadata(&path).map_err(|e| format!("cannot read {arg}: {e}"))?;
    if meta.len() > input::MAX_FILE_BYTES as u64 {
        return Err(format!("{arg}: the file is over {} MiB", input::MAX_FILE_BYTES >> 20));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {arg}: {e}"))?;
    input::parse_tasks(&text).map_err(|e| format!("{arg}: {e}"))
}

impl Command for BatchCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let env = self.env(cx);
            let args = args.trim();
            let (sub, rest) = args.split_once(char::is_whitespace).map_or((args, ""), |(a, b)| (a, b.trim()));
            match sub {
                "run" => self.start(&env, rest).await,
                "status" => self.status(&env, rest).await,
                "collect" => self.collect(&env, rest).await,
                "cancel" => self.cancel(&env, rest).await,
                "list" => self.list(&env).await,
                _ => env.ctx.warn(USAGE.to_string()).await,
            }
        })
    }
}

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let Some(registry) = b.get::<commands::Registry>() else { return };
    let command = Arc::new(BatchCommand::new(p.home.clone()));
    b.put(command.clone());
    registry.register(command);
}
