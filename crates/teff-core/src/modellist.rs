//! `modellist.toml` (which models the pickers show) and the background list refresh.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use teff_provider::model_list;
use teff_provider::{ProviderEntry, ProviderError, Secret};

use crate::engine::EngineBuilder;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::models::{ModelChoice, Models, RoleModels};
use crate::session::Prepared;

/// Providers fetched at the same time, and the time each gets.
const PARALLEL: usize = 4;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

// ---- modellist.toml ----

/// One `[providers.<id>]` table.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Table {
    /// Allowed ids as globs (`*` matches any run of characters); absent allows every id.
    pub models: Option<Vec<String>>,
    /// Exact ids, shown even when `models` does not match them, and listed first.
    pub active: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct File {
    providers: BTreeMap<String, Table>,
}

/// The tables in force: the user file's, with the project file's replacing them per provider.
// [SOT:models:allowed] allowed globs and active ids per provider, project over user
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelList {
    tables: BTreeMap<String, Table>,
}

/// What [`load`] read: the list, and one notice line for each file that did not parse.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub list: ModelList,
    pub notices: Vec<String>,
}

/// Reads both files; one that does not parse is ignored with a notice, a missing one says nothing.
pub fn load(user: &Path, project: &Path) -> Loaded {
    let mut out = Loaded::default();
    for path in [user, project] {
        match read(path) {
            Ok(Some(file)) => out.list.tables.extend(file.providers),
            Ok(None) => {}
            Err(why) => out.notices.push(format!(
                "{} did not parse ({why}); it is ignored and every model shows",
                path.display()
            )),
        }
    }
    out
}

fn read(path: &Path) -> Result<Option<File>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let file = toml::from_str::<File>(&text).map_err(|e| {
        e.message().lines().next().unwrap_or("invalid").to_string()
    })?;
    Ok(Some(file))
}

impl ModelList {
    pub fn table(&self, provider: &str) -> Option<&Table> {
        self.tables.get(provider)
    }

    /// A provider with no table shows every model; an `active` id always shows.
    pub fn allows(&self, provider: &str, model: &str) -> bool {
        let Some(table) = self.tables.get(provider) else {
            return true;
        };
        if table.active.iter().any(|a| a == model) {
            return true;
        }
        match &table.models {
            None => true,
            Some(globs) => globs.iter().any(|g| glob_match(g, model)),
        }
    }

    /// `choices` without the disallowed models: the active ones first (in `active` order within
    /// a provider), then the rest in the order given.
    pub fn apply(&self, choices: Vec<ModelChoice>) -> Vec<ModelChoice> {
        let mut active: Vec<(usize, usize, ModelChoice)> = Vec::new();
        let mut rest = Vec::new();
        let mut providers: Vec<String> = Vec::new();
        for choice in choices {
            let provider = &choice.key.provider;
            if !self.allows(provider, &choice.key.model) {
                continue;
            }
            let position = self
                .tables
                .get(provider)
                .and_then(|t| t.active.iter().position(|a| *a == choice.key.model));
            match position {
                Some(at) => {
                    let order = providers.iter().position(|p| p == provider).unwrap_or_else(|| {
                        providers.push(provider.clone());
                        providers.len() - 1
                    });
                    active.push((order, at, choice));
                }
                None => rest.push(choice),
            }
        }
        active.sort_by_key(|(order, at, _)| (*order, *at));
        active.into_iter().map(|(_, _, c)| c).chain(rest).collect()
    }
}

/// `*` matches any run of characters (also none and `/`); the rest is literal and case-sensitive.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let [first, middle @ .., last] = parts.as_slice() else {
        return pattern == text;
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

// ---- background refresh ----

/// What the refresh needs of the running models: the registry's providers and a reload.
pub trait Listing: Send + Sync {
    fn providers(&self) -> Vec<ProviderEntry>;
    fn reload(&self);
}

impl Listing for RoleModels {
    fn providers(&self) -> Vec<ProviderEntry> {
        self.provider_entries()
    }
    fn reload(&self) {
        Models::reload(self, self.current_settings());
    }
}

pub type Fetch = Arc<
    dyn Fn(ProviderEntry, Option<Secret>) -> BoxFuture<'static, Result<Vec<String>, ProviderError>>
        + Send
        + Sync,
>;
pub type KeyOf = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;
pub type Now = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Fetches the stale or missing lists of keyed or local providers and reloads once if any changed.
pub struct Refresher {
    cache_dir: PathBuf,
    listing: Arc<dyn Listing>,
    fetch: Fetch,
    key: KeyOf,
    now: Now,
}

impl Refresher {
    /// Production: each provider's own `GET /models`, the keys as every call finds them.
    pub fn new(cache_dir: PathBuf, listing: Arc<dyn Listing>) -> Self {
        Refresher {
            cache_dir,
            listing,
            fetch: Arc::new(|entry, key| {
                Box::pin(async move { model_list::fetch(&entry, key.as_ref(), FETCH_TIMEOUT).await })
            }),
            key: Arc::new(|entry| {
                teff_provider::keys::lookup(&entry.id, &entry.key_env).map(|(secret, _)| secret)
            }),
            now: Arc::new(|| teff_provider::probe::unix_secs(std::time::SystemTime::now())),
        }
    }

    /// Tests: the fetch, the key lookup and the clock injected.
    pub fn with_parts(
        cache_dir: PathBuf,
        listing: Arc<dyn Listing>,
        fetch: Fetch,
        key: KeyOf,
        now: Now,
    ) -> Self {
        Refresher { cache_dir, listing, fetch, key, now }
    }

    /// The providers to fetch now, with their keys.
    pub fn due(&self) -> Vec<(ProviderEntry, Option<Secret>)> {
        let now = (self.now)();
        self.listing
            .providers()
            .into_iter()
            .filter_map(|entry| {
                let key = (self.key)(&entry);
                if key.is_none() && !entry.local {
                    return None;
                }
                let fresh = model_list::cached(&self.cache_dir, &entry.id)
                    .is_some_and(|file| !model_list::is_stale(&file, now));
                (!fresh).then_some((entry, key))
            })
            .collect()
    }

    /// One pass; the number of lists that changed. A failed fetch keeps the old list and says
    /// nothing.
    pub async fn run(&self) -> usize {
        let due = self.due();
        let now = (self.now)();
        let changed = futures_util::stream::iter(due)
            .map(|(entry, key)| async move {
                let id = entry.id.clone();
                let mut ids = (self.fetch)(entry, key).await.ok()?;
                ids.sort();
                ids.dedup();
                if ids.is_empty() {
                    return None;
                }
                let changed = model_list::cached(&self.cache_dir, &id)
                    .is_none_or(|old| old.models != ids);
                let file = model_list::ListFile { fetched_at: now, models: ids };
                model_list::write(&self.cache_dir, &id, &file).ok()?;
                Some(changed)
            })
            .buffer_unordered(PARALLEL)
            .filter_map(|changed| async move { changed })
            .filter(|changed| std::future::ready(*changed))
            .count()
            .await;
        if changed > 0 {
            self.listing.reload();
        }
        changed
    }
}

/// `SessionStart`: starts one detached refresh and returns at once.
struct RefreshHook {
    refresher: Arc<Refresher>,
    started: AtomicBool,
}

impl Hook for RefreshHook {
    fn name(&self) -> &str {
        "model lists"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::SessionStart
    }
    fn run<'a>(&'a self, _: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if !self.started.swap(true, Ordering::SeqCst) {
                let refresher = self.refresher.clone();
                tokio::spawn(async move {
                    refresher.run().await;
                });
            }
            HookReply::default()
        })
    }
}

/// The hook for `refresher`, for the wiring list and for tests.
pub fn hook(refresher: Arc<Refresher>) -> Arc<dyn Hook> {
    Arc::new(RefreshHook { refresher, started: AtomicBool::new(false) })
}

/// Builds the session's models with the picker filter and starts the refresh at `SessionStart`.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    wire(b, p, !cfg!(feature = "testing"));
}

/// [`install`] with the refresh switched on or off.
pub fn wire(b: &mut EngineBuilder, p: &Prepared, refresh: bool) {
    if let Some(models) = b.take_models() {
        b.models(models);
        return;
    }
    let cache = p.home.cache();
    let Ok(models) = RoleModels::new(Arc::new(p.settings.clone()), &cache) else {
        // The session open reports the same error with its own message.
        return;
    };
    let project = p.project.root.join(".teff").join("modellist.toml");
    let models = Arc::new(models.with_modellist(p.home.modellist_toml(), project));
    b.models(models.clone());
    if refresh {
        b.hook(hook(Arc::new(Refresher::new(cache, models))));
    }
}
