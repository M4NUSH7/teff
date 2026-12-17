//! Which model answers a call: `Models` is the loop's view, `RoleModels` the production
//! implementation over the workflow's role lists, the provider registry and the fallback.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime};

use teff_provider::cache::CacheMode;
use teff_provider::fallback::{Fallback, ModelKey};
use teff_provider::key_failover::Failover;
use teff_provider::keys::{KeyVault, tag};
use teff_provider::provider::ConfigError;
use teff_provider::{
    Effort, ModelEntry, Price, Provider, ProviderEntry, ProviderError, Registry, Secret, Usage,
};

use crate::config::cache::CachePolicy;
use crate::config::{self, ModelRef, Settings};
use crate::protocol::Role;
use crate::providers;

pub struct Picked {
    pub provider: Arc<dyn Provider>,
    pub key: ModelKey,
    pub entry: ModelEntry,
    pub effort: Option<Effort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickError {
    /// The role has no usable model; `hint` is the one line to show.
    NoModel { role: Role, hint: String },
    /// Every model of the role is exhausted until `until`.
    Exhausted { until: SystemTime },
}

/// The own model list and effort of one agent entry; inside [`AgentModels::scope`] every `pick` of the task answers from it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentModels {
    pub agent: String,
    pub models: Vec<ModelRef>,
    pub effort: Option<Effort>,
}

tokio::task_local! {
    static AGENT_MODELS: AgentModels;
}

impl AgentModels {
    /// Runs `work` with this list answering `pick` and `pick_avoiding` in the same task.
    pub async fn scope<F: Future>(self, work: F) -> F::Output {
        AGENT_MODELS.scope(self, work).await
    }

    /// The list in force for the running task, if its agent set one.
    pub fn current() -> Option<AgentModels> {
        AGENT_MODELS.try_with(Clone::clone).ok().filter(|m| !m.models.is_empty())
    }

    /// The effort word of an entry (`low`, `medium`, `high`, `none`).
    pub fn parse_effort(text: &str) -> Option<Effort> {
        match text {
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            "none" => Some(Effort::None),
            _ => None,
        }
    }
}

pub trait Models: Send + Sync {
    fn pick(&self, role: Role) -> Result<Picked, PickError>;
    /// `RateLimited` and `QuotaExhausted` feed the fallback.
    fn report(&self, key: &ModelKey, err: &ProviderError);
    /// The name of the key `key`'s provider was connected with; read when the model is picked, before the request.
    fn key_in_use(&self, _key: &ModelKey) -> Option<String> {
        None
    }
    /// The last four characters of the key `key`'s provider was connected with; none for a key under twelve characters.
    fn key_tail(&self, _key: &ModelKey) -> Option<String> {
        None
    }
    /// [`Models::report`] for a request that used the key `used`; a report for a key no longer active changes nothing.
    fn report_used(&self, key: &ModelKey, _used: Option<&str>, err: &ProviderError) {
        self.report(key, err)
    }
    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64>;
    /// Session-only model for a role (`/model`); `None` clears it. Default: refused.
    fn set_override(&self, _role: Role, _key: Option<ModelKey>) -> Result<(), String> {
        Err("model override not supported".into())
    }
    /// For `/model` and the status bar.
    fn current(&self, _role: Role) -> Option<ModelKey> {
        None
    }
    /// The first usable model of an agent entry's own list. Default: the role's.
    fn current_for(&self, role: Role, _agent: &AgentModels) -> Option<ModelKey> {
        self.current(role)
    }
    /// The first usable entry of the role's list other than `avoid` (independent review);
    /// falls back to `pick` when the list has no other entry.
    fn pick_avoiding(&self, role: Role, _avoid: &ModelKey) -> Result<Picked, PickError> {
        self.pick(role)
    }
    /// New settings for the next request: roles, effort and providers change live. `RoleModels`
    /// rebuilds its registry and drops every cached fallback and every connected provider (a
    /// key changed in the keychain is not part of the provider's entry); session overrides
    /// stay.
    fn reload(&self, _settings: Arc<Settings>) {}
    /// Session-only effort for a role (`/model`'s `f`); `None` clears it. Default: refused.
    fn set_effort(&self, _role: Role, _effort: Option<Effort>) -> Result<(), String> {
        Err("effort override not supported".into())
    }
    /// The override if set, else the settings' effort for the role.
    fn effort(&self, _role: Role) -> Option<Effort> {
        None
    }
    /// Every model of every configured provider, sorted by provider then model.
    fn choices(&self) -> Vec<ModelChoice> {
        Vec::new()
    }
    /// The models a picker shows; `choices` until a model list narrows it.
    fn picker_choices(&self) -> Vec<ModelChoice> {
        self.choices()
    }

    /// Notice lines the pickers have not shown yet (a `modellist.toml` that did not parse), each once.
    fn take_picker_notices(&self) -> Vec<String> {
        Vec::new()
    }
    /// Notice lines a key failover queued, drained once.
    fn take_notices(&self) -> Vec<String> {
        Vec::new()
    }
    /// The prompt-caching policy of a role for the next request; asked on every call.
    fn cache_policy(&self, role: Role) -> CachePolicy {
        CachePolicy::builtin(config_role(role))
    }
    /// How `entry`, served by `key`'s provider, caches. Default: as a remote provider.
    fn cache_mode(&self, _key: &ModelKey, entry: &ModelEntry) -> CacheMode {
        teff_provider::cache::mode_for(entry, false)
    }
    /// Whether `key` is not the role's first usable model (a fallback answered).
    fn is_fallback(&self, _role: Role, _key: &ModelKey) -> bool {
        false
    }
}

/// One model `/model` and the pickers offer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoice {
    pub image_input: bool,
    pub key: ModelKey,
    /// The model id's `:suffix` (`free` in `vendor/model:free`).
    pub variant: Option<String>,
    pub context: u64,
    pub tools: bool,
    pub reasoning: bool,
    pub price: Option<Price>,
    /// False: the provider is configured but no key was found (shown dim).
    pub has_key: bool,
}

pub type ConnectFn = Arc<
    dyn Fn(&ProviderEntry, &ModelEntry, Option<Secret>) -> Result<Arc<dyn Provider>, ProviderError>
        + Send
        + Sync,
>;
pub type KeyFn = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

#[derive(Default)]
struct Inner {
    fallbacks: HashMap<Role, Fallback>,
    providers: HashMap<ModelKey, Arc<dyn Provider>>,
    /// The vault key name each connected provider was built with; none without a vault.
    used_keys: HashMap<ModelKey, String>,
    /// The last four characters of the key each connected provider was built with.
    key_tails: HashMap<ModelKey, String>,
    overrides: HashMap<Role, ModelKey>,
    efforts: HashMap<Role, Effort>,
    /// One chain per agent entry that sets its own `models`, by agent name.
    agents: HashMap<String, Fallback>,
}

/// Production: `Workflow::models_for` (ADR 0001 fallbacks, `roles.default`), `Registry`, key
/// lookup, one `Fallback` per role persisted in `cache/exhausted.json`, one connected provider
/// per key. Settings and registry are swapped by [`Models::reload`].
pub struct RoleModels {
    settings: RwLock<Arc<Settings>>,
    registry: RwLock<Arc<Registry>>,
    state_file: std::path::PathBuf,
    connect: ConnectFn,
    keys: KeyFn,
    clock: Clock,
    inner: Mutex<Inner>,
    /// `modellist.toml` paths and the notices already given (see [`RoleModels::with_modellist`]).
    modellist: Mutex<ModelListState>,
    /// The vault a key failover switches in; `None` turns failover off.
    vault: Option<Arc<dyn KeyVault + Send + Sync>>,
    failover: Failover,
    /// Failover notices not yet drained by `take_notices`.
    notices: Mutex<Vec<String>>,
}

#[derive(Default)]
struct ModelListState {
    files: Option<(std::path::PathBuf, std::path::PathBuf)>,
    announced: std::collections::HashSet<String>,
    unread: Vec<String>,
}

impl RoleModels {
    /// Builds the registry as `teff` runs it: the refreshed catalogue in `cache_dir` when it is
    /// newer than the embedded one, `[providers.*]` on top, then the capabilities `teff provider
    /// check` probed; connects through `teff_provider::wire::connect`; keeps its fallback state
    /// in `<cache_dir>/exhausted.json`.
    pub fn new(settings: Arc<Settings>, cache_dir: &Path) -> Result<Self, ConfigError> {
        let models = Self::with_cache(
            settings,
            cache_dir,
            Arc::new(teff_provider::wire::connect),
            Arc::new(|entry| {
                teff_provider::keys::lookup(&entry.id, &entry.key_env).map(|(secret, _)| secret)
            }),
            Arc::new(SystemTime::now),
        )?;
        Ok(models.with_key_vault(Arc::new(teff_provider::keys::OsVault::default_location())))
    }

    /// [`RoleModels::new`] with the connector, the key lookup and the clock injected.
    pub fn with_cache(
        settings: Arc<Settings>,
        cache_dir: &Path,
        connect: ConnectFn,
        keys: KeyFn,
        clock: Clock,
    ) -> Result<Self, ConfigError> {
        let registry = Registry::load(cache_dir, &providers::provider_settings(&settings.config))?;
        Ok(Self::from_parts(
            settings,
            registry,
            cache_dir.join("exhausted.json"),
            connect,
            keys,
            clock,
        ))
    }

    /// Everything injected: tests supply the connector, the key lookup and the clock.
    pub fn from_parts(
        settings: Arc<Settings>,
        registry: Registry,
        state_file: std::path::PathBuf,
        connect: ConnectFn,
        keys: KeyFn,
        clock: Clock,
    ) -> Self {
        RoleModels {
            settings: RwLock::new(settings),
            registry: RwLock::new(Arc::new(registry)),
            state_file,
            connect,
            keys,
            clock,
            inner: Mutex::new(Inner::default()),
            modellist: Mutex::new(ModelListState::default()),
            vault: None,
            failover: Failover::new(),
            notices: Mutex::new(Vec::new()),
        }
    }

    /// The pickers read `modellist.toml` from `user` and `project` (see `crate::modellist`).
    pub fn with_modellist(self, user: std::path::PathBuf, project: std::path::PathBuf) -> Self {
        self.modellist.lock().unwrap_or_else(|p| p.into_inner()).files = Some((user, project));
        self
    }

    /// The vault a key failover switches the active key in.
    pub fn with_key_vault(mut self, vault: Arc<dyn KeyVault + Send + Sync>) -> Self {
        self.vault = Some(vault);
        self
    }

    // A limited key of an opted-in provider moves to its next stored key.
    fn fail_over(&self, key: &ModelKey, err: &ProviderError) -> bool {
        if !matches!(err, ProviderError::RateLimited { .. } | ProviderError::QuotaExhausted { .. }) {
            return false;
        }
        let Some(vault) = &self.vault else {
            return false;
        };
        if !self.settings().config.providers.get(&key.provider).is_some_and(|p| p.key_failover) {
            return false;
        }
        // A set key variable wins over the vault: a rebuilt provider would read it again.
        if self.registry().provider(&key.provider).is_some_and(|e| e.key_env.iter().any(|n| env_has_value(n))) {
            return false;
        }
        let Some(name) = self.failover.next(vault.as_ref(), &key.provider, Instant::now()) else {
            return false;
        };
        let Some(next) = vault.get_named(&key.provider, &name) else {
            return false;
        };
        if vault.set_active(&key.provider, &name).is_err() {
            return false;
        }
        {
            let mut inner = self.lock();
            inner.providers.retain(|k, _| k.provider != key.provider);
            inner.used_keys.retain(|k, _| k.provider != key.provider);
        }
        let text = format!(
            "keys: {} switched to key {name} ({}) after a rate limit; a key on another account bills that account",
            key.provider,
            tag(&Secret::new(next))
        );
        self.notices.lock().unwrap_or_else(|p| p.into_inner()).push(text);
        true
    }

    /// The providers of the registry now in force.
    pub fn provider_entries(&self) -> Vec<ProviderEntry> {
        self.registry().providers().cloned().collect()
    }

    /// The settings the models were last built or reloaded from.
    pub fn current_settings(&self) -> Arc<Settings> {
        self.settings()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn settings(&self) -> Arc<Settings> {
        self.settings.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn registry(&self) -> Arc<Registry> {
        self.registry.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The registry for `settings` as `new` builds it; the cache folder is the state file's.
    fn build_registry(&self, settings: &Settings) -> Result<Registry, ConfigError> {
        let cache_dir = self.state_file.parent().unwrap_or(Path::new("."));
        Registry::load(cache_dir, &providers::provider_settings(&settings.config))
    }

    fn fallback<'a>(&self, inner: &'a mut Inner, role: Role) -> Result<&'a mut Fallback, PickError> {
        if let std::collections::hash_map::Entry::Vacant(slot) = inner.fallbacks.entry(role) {
            let settings = self.settings();
            let plain = settings
                .workflow
                .models_for(config_role(role))
                .map_err(|e| PickError::NoModel { role, hint: e.hint })?;
            // the reviewer list is ordered against the model that writes: the implementor in force
            let writer = if role == Role::Reviewer {
                let forced = inner.overrides.get(&Role::Implementor);
                forced
                    .map(|k| ModelRef { provider: k.provider.clone(), model: k.model.clone() })
                    .or_else(|| settings.workflow.models_for(config::Role::Implementor).ok().and_then(|l| l.first().cloned()))
            } else {
                None
            };
            let listed = match writer {
                Some(writer) => config::profile::reviewer_models(&settings.workflow, &writer),
                None => plain.to_vec(),
            };
            let list = listed
                .iter()
                .map(|m| ModelKey {
                    provider: m.provider.clone(),
                    model: m.model.clone(),
                })
                .collect();
            slot.insert(Fallback::new_at(
                list,
                self.state_file.clone(),
                providers::windows(&settings.config),
                (self.clock)(),
            ));
        }
        Ok(inner.fallbacks.get_mut(&role).expect("inserted above"))
    }

    fn agent_fallback<'a>(&self, inner: &'a mut Inner, scope: &AgentModels) -> &'a mut Fallback {
        let settings = self.settings();
        inner.agents.entry(scope.agent.clone()).or_insert_with(|| {
            let list = scope
                .models
                .iter()
                .map(|m| ModelKey { provider: m.provider.clone(), model: m.model.clone() })
                .collect();
            Fallback::new_at(list, self.state_file.clone(), providers::windows(&settings.config), (self.clock)())
        })
    }

    fn settings_effort(&self, role: Role) -> Option<Effort> {
        let settings = self.settings();
        let e = &settings.workflow.effort;
        let text = match role {
            Role::Orchestrator => &e.orchestrator,
            Role::Implementor => &e.implementor,
            Role::Worker => &e.worker,
            Role::Reviewer => &e.reviewer,
            Role::Utility => &e.utility,
        };
        match text.as_str() {
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            "none" => Some(Effort::None),
            _ => None,
        }
    }

    fn effort_in(&self, inner: &Inner, role: Role) -> Option<Effort> {
        inner.efforts.get(&role).copied().or_else(|| self.settings_effort(role))
    }

    fn connected(
        &self,
        inner: &mut Inner,
        role: Role,
        key: &ModelKey,
    ) -> Result<(Arc<dyn Provider>, ModelEntry), PickError> {
        let no_model = |hint: String| PickError::NoModel { role, hint };
        let registry = self.registry();
        let entry = registry.provider(&key.provider).ok_or_else(|| {
            no_model(format!(
                "provider `{}` is not configured; add it with `teff provider add {}`",
                key.provider, key.provider
            ))
        })?;
        let model = entry.model_or_default(&key.model);
        if let Some(p) = inner.providers.get(key) {
            return Ok((p.clone(), model));
        }
        let secret = (self.keys)(entry);
        if secret.is_none() && !entry.local {
            return Err(no_model(format!(
                "no API key for provider `{}`; add one with `teff provider add {}`",
                key.provider, key.provider
            )));
        }
        let tail = secret.as_ref().and_then(|s| tail_of(s.expose()));
        let provider = (self.connect)(entry, &model, secret)
            .map_err(|e| no_model(format!("cannot connect to {key}: {e}")))?;
        inner.providers.insert(key.clone(), provider.clone());
        match tail {
            Some(tail) => inner.key_tails.insert(key.clone(), tail),
            None => inner.key_tails.remove(key),
        };
        if let Some(vault) = &self.vault {
            inner.used_keys.insert(key.clone(), vault.active(&key.provider));
        }
        Ok((provider, model))
    }

    /// First usable (not exhausted, connectable) entry of the role's list, optionally
    /// skipping `avoid`. Session overrides apply only when `avoid` is `None`.
    fn pick_from(&self, role: Role, avoid: Option<&ModelKey>) -> Result<Picked, PickError> {
        let now = (self.clock)();
        let scope = AgentModels::current();
        let mut inner = self.lock();
        if avoid.is_none()
            && scope.is_none()
            && let Some(key) = inner.overrides.get(&role).cloned()
        {
            let (provider, entry) = self.connected(&mut inner, role, &key)?;
            return Ok(Picked {
                provider,
                key,
                entry,
                effort: self.effort_in(&inner, role),
            });
        }
        let keys = match &scope {
            Some(m) => self.agent_fallback(&mut inner, m).list().to_vec(),
            None => self.fallback(&mut inner, role)?.list().to_vec(),
        };
        let effort = |inner: &Inner| scope.as_ref().and_then(|m| m.effort).or_else(|| self.effort_in(inner, role));
        let mut earliest: Option<SystemTime> = None;
        let mut last_err: Option<PickError> = None;
        for key in keys {
            if avoid.is_some_and(|a| a == &key) {
                continue;
            }
            let chain = match &scope {
                Some(m) => inner.agents.get(&m.agent),
                None => inner.fallbacks.get(&role),
            };
            if let Some(until) = chain.and_then(|fb| fb.exhausted_until(&key.provider, now))
            {
                earliest = Some(earliest.map_or(until, |e| e.min(until)));
                continue;
            }
            match self.connected(&mut inner, role, &key) {
                Ok((provider, entry)) => {
                    return Ok(Picked {
                        provider,
                        key,
                        entry,
                        effort: effort(&inner),
                    });
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            return Err(e);
        }
        if let Some(until) = earliest {
            return Err(PickError::Exhausted { until });
        }
        Err(PickError::NoModel {
            role,
            hint: format!("no usable model for the {role:?} role"),
        })
    }
}

/// The last four characters of a key of at least twelve; a shorter key is never named.
fn tail_of(key: &str) -> Option<String> {
    let chars: Vec<char> = key.chars().collect();
    (chars.len() >= 12).then(|| chars[chars.len() - 4..].iter().collect())
}

impl Models for RoleModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.pick_from(role, None)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        // A switched key is fresh: the provider stays usable, so the fallback hears nothing.
        if self.fail_over(key, err) {
            return;
        }
        let now = (self.clock)();
        let mut inner = self.lock();
        let inner = &mut *inner;
        for fallback in inner.fallbacks.values_mut().chain(inner.agents.values_mut()) {
            fallback.report(key, err, now);
        }
    }

    fn key_in_use(&self, key: &ModelKey) -> Option<String> {
        self.lock().used_keys.get(key).cloned()
    }

    fn key_tail(&self, key: &ModelKey) -> Option<String> {
        self.lock().key_tails.get(key).cloned()
    }

    fn report_used(&self, key: &ModelKey, used: Option<&str>, err: &ProviderError) {
        // A request that used a key other than the active one has nothing to switch away from.
        if let (Some(used), Some(vault)) = (used, &self.vault)
            && used != vault.active(&key.provider)
        {
            return;
        }
        self.report(key, err)
    }

    fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *self.notices.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.registry().price(&key.provider, &key.model, usage)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        let mut inner = self.lock();
        match key {
            None => {
                inner.overrides.remove(&role);
            }
            Some(key) => {
                if self.registry().provider(&key.provider).is_none() {
                    return Err(format!("provider `{}` is not configured", key.provider));
                }
                inner.overrides.insert(role, key);
            }
        }
        // the cached reviewer list is ordered against the implementor, so it is rebuilt
        if role == Role::Implementor {
            inner.fallbacks.remove(&Role::Reviewer);
        }
        Ok(())
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        let now = (self.clock)();
        let mut inner = self.lock();
        if let Some(key) = inner.overrides.get(&role) {
            return Some(key.clone());
        }
        self.fallback(&mut inner, role)
            .ok()?
            .current(now)
            .ok()
            .cloned()
    }

    fn current_for(&self, role: Role, agent: &AgentModels) -> Option<ModelKey> {
        if agent.models.is_empty() {
            return self.current(role);
        }
        let now = (self.clock)();
        let mut inner = self.lock();
        self.agent_fallback(&mut inner, agent).current(now).ok().cloned()
    }

    fn reload(&self, settings: Arc<Settings>) {
        // A registry that cannot be built (an incomplete custom provider) keeps the old state;
        // `CommandCx::reload_settings` reports that error before calling here.
        let Ok(registry) = self.build_registry(&settings) else {
            return;
        };
        let mut inner = self.lock();
        inner.fallbacks.clear();
        inner.agents.clear();
        // Connections are cheap to rebuild on the next pick, and only a new one sees a key
        // that `/provider` changed or cleared.
        inner.providers.clear();
        inner.used_keys.clear();
        *self.registry.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(registry);
        *self.settings.write().unwrap_or_else(|p| p.into_inner()) = settings;
    }

    fn set_effort(&self, role: Role, effort: Option<Effort>) -> Result<(), String> {
        let mut inner = self.lock();
        match effort {
            Some(e) => inner.efforts.insert(role, e),
            None => inner.efforts.remove(&role),
        };
        Ok(())
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        let inner = self.lock();
        self.effort_in(&inner, role)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        let settings = self.settings();
        let registry = self.registry();
        let mut out = Vec::new();
        for entry in registry.providers() {
            // Configured: a `[providers.<id>]` section or a key found. A local server needs
            // no key.
            let found = (self.keys)(entry).is_some();
            if !found && !settings.config.providers.contains_key(&entry.id) {
                continue;
            }
            let has_key = found || entry.local;
            let mut models: Vec<&ModelEntry> = entry.models.iter().collect();
            models.sort_by(|a, b| a.id.cmp(&b.id));
            for m in models {
                out.push(ModelChoice {
                    image_input: m.caps.image_input,
                    key: ModelKey {
                        provider: entry.id.clone(),
                        model: m.id.clone(),
                    },
                    variant: m.id.split_once(':').map(|(_, v)| v.to_string()),
                    context: m.context,
                    tools: m.caps.tools,
                    reasoning: m.caps.reasoning,
                    price: m.price,
                    has_key,
                });
            }
        }
        out
    }

    // [SOT:models:allowed] the pickers' view: `choices` narrowed by modellist.toml, read per call
    fn picker_choices(&self) -> Vec<ModelChoice> {
        let choices = self.choices();
        let mut state = self.modellist.lock().unwrap_or_else(|p| p.into_inner());
        let Some((user, project)) = state.files.clone() else {
            return choices;
        };
        let loaded = crate::modellist::load(&user, &project);
        for notice in loaded.notices {
            if state.announced.insert(notice.clone()) {
                state.unread.push(notice);
            }
        }
        loaded.list.apply(choices)
    }

    fn take_picker_notices(&self) -> Vec<String> {
        std::mem::take(&mut self.modellist.lock().unwrap_or_else(|p| p.into_inner()).unread)
    }

    // The lifetime is the one the role's first model is given, fitted to what its provider takes.
    fn cache_policy(&self, role: Role) -> CachePolicy {
        let settings = self.settings();
        let mut policy = config::cache::policy(&settings, config_role(role));
        let first = settings.workflow.models_for(config_role(role)).ok().and_then(|l| l.first().cloned());
        if let Some(first) = first
            && let Some(provider) = self.registry().provider(&first.provider)
        {
            let entry = provider.model_or_default(&first.model);
            policy.ttl = teff_provider::cache::fit(policy.ttl, teff_provider::cache::accepted(&entry, provider));
        }
        policy
    }

    fn cache_mode(&self, key: &ModelKey, entry: &ModelEntry) -> CacheMode {
        match self.registry().provider(&key.provider) {
            Some(provider) => teff_provider::cache::mode(entry, provider),
            None => teff_provider::cache::mode_for(entry, false),
        }
    }

    // No override for the role and `key` is not the first entry of its resolved list.
    fn is_fallback(&self, role: Role, key: &ModelKey) -> bool {
        let scope = AgentModels::current();
        let mut inner = self.lock();
        if let Some(m) = &scope {
            return self.agent_fallback(&mut inner, m).list().first().is_some_and(|first| first != key);
        }
        if inner.overrides.contains_key(&role) {
            return false;
        }
        self.fallback(&mut inner, role)
            .ok()
            .and_then(|fb| fb.list().first().map(|first| first != key))
            .unwrap_or(false)
    }

    fn pick_avoiding(&self, role: Role, avoid: &ModelKey) -> Result<Picked, PickError> {
        let scope = AgentModels::current();
        let other = {
            let mut inner = self.lock();
            match &scope {
                Some(m) => self.agent_fallback(&mut inner, m).list().iter().any(|k| k != avoid),
                None => match self.fallback(&mut inner, role) {
                    Ok(fb) => fb.list().iter().any(|k| k != avoid),
                    Err(_) => false,
                },
            }
        };
        if other {
            self.pick_from(role, Some(avoid))
        } else {
            self.pick(role)
        }
    }
}

// A variable with a non-blank value, as `keys::env_or_stored` reads it.
fn env_has_value(name: &str) -> bool {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty()).is_some()
}

fn config_role(role: Role) -> config::Role {
    match role {
        Role::Orchestrator => config::Role::Orchestrator,
        Role::Implementor => config::Role::Implementor,
        Role::Worker => config::Role::Worker,
        Role::Reviewer => config::Role::Reviewer,
        Role::Utility => config::Role::Utility,
    }
}

#[cfg(test)]
mod tests {
    use super::tail_of;

    #[test]
    fn only_a_long_key_gives_its_last_four_characters() {
        assert_eq!(tail_of("sk-live-7f3a").as_deref(), Some("7f3a"));
        assert_eq!(tail_of("sk-live-7f3"), None);
    }
}
