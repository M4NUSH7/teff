//! `/providers-decisions`: choose which provider serves typed decisions and set its key in place.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use teff_core::commands::{
    Command, CommandSpec, Registry, applied, complain, menu_key, menu_key_prompt, menu_row,
    open_menu, say,
};
use teff_core::config::{Settings, Target, TeffHome};
use teff_core::engine::{CommandCx, EngineBuilder};
use teff_core::gate::view::judge::{LaneState, source_rows};
use teff_core::judge_discover::{self, PickFn};
use teff_core::judge_source::{
    self, Chosen, Deps, DepsFn, Outcome, Resolution, SourceState, Tried, Why, unix_now,
};
use teff_core::protocol::{Menu, MenuAct, MenuPrompt, RowMark};
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionProviders, Family, ListedProvider, Picked};
use teff_provider::keys::{self, KeySource, KeyVault, Secret};
use teff_provider::{ProviderEntry, Registry as ProviderRegistry, model_list};

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Vault = Arc<dyn KeyVault + Send + Sync>;

const MENU: &str = "decisions-source";
/// The menu's title; the panel knows the decisions screen by it.
pub(crate) const TITLE: &str = "Typed-decision source";
const USAGE: &str = "/providers-decisions [auto | vercel | openrouter | typesafe | opencode-go | opencode]";
/// The reason `judge_source` gives when it has no model to ask.
const NO_MODEL: &str = "no model to probe";
const UNSUPPORTED: &str = "no supported decision model in this provider's list";

// [SOT:judge:source-cmd] Adds /providers-decisions; only the interactive launch calls it.
pub fn register(b: &mut EngineBuilder, home: TeffHome, launch: PathBuf) {
    let registry = b
        .get::<Registry>()
        .expect("commands::install runs before the binary's commands");
    let vault: Vault = Arc::new(keys::OsVault::new(home.credentials_json()));
    let env: EnvFn = Arc::new(|name| std::env::var(name).ok());
    let deps = real_deps(home.clone(), vault.clone(), env.clone());
    registry.register(Arc::new(DecisionSource::new(home, launch, vault, env, deps)));
}

/// The catalogue and capabilities from disk, with keys looked up in `vault` and `env`.
fn real_deps(home: TeffHome, vault: Vault, env: EnvFn) -> DepsFn {
    Arc::new(move || {
        let mut deps = Deps::real(&home);
        deps.key = key_fn(vault.clone(), env.clone());
        deps
    })
}

/// The key of a provider: its variables first, then the vault.
pub fn key_fn(vault: Vault, env: EnvFn) -> judge_source::KeyFn {
    Arc::new(move |entry| lookup(entry, &vault, &env).map(|(key, _)| key))
}

fn lookup(
    entry: &ProviderEntry,
    vault: &Vault,
    env: &EnvFn,
) -> Option<(Secret, KeySource)> {
    keys::lookup_with(&entry.id, &entry.key_env, &|name| env(name), &**vault)
}

/// The key a row uses, and whether it was typed for the row itself.
struct Held {
    secret: Secret,
    from: KeySource,
    own: bool,
}

/// The last check of a source: the key it was made with and why it failed.
#[derive(Clone)]
struct Check {
    key_tag: String,
    failed: Option<String>,
    at: Option<u64>,
}

pub struct DecisionSource {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    vault: Vault,
    env: EnvFn,
    deps: DepsFn,
    checked: Mutex<BTreeMap<String, Check>>,
}

impl DecisionSource {
    pub fn new(home: TeffHome, launch: PathBuf, vault: Vault, env: EnvFn, deps: DepsFn) -> Self {
        DecisionSource {
            spec: CommandSpec::new(
                "providers-decisions",
                "Choose the typed-decision source and its key",
                USAGE,
            )
            .with_args(&["auto", "vercel", "openrouter", "typesafe", "opencode-go", "opencode"]),
            home,
            launch,
            vault,
            env,
            deps,
            checked: Mutex::default(),
        }
    }

    fn project(&self) -> Result<teff_core::config::ProjectRef, String> {
        teff_store::project::discover(&self.launch).map_err(|e| e.to_string())
    }

    fn settings(&self) -> Result<Settings, String> {
        let project = self.project()?;
        judge_source::load_settings(&self.home, &project, &self.launch)
            .ok_or_else(|| "the configuration could not be read".to_string())
    }

    fn write(&self, key: &str, value: &str) -> Result<(), String> {
        let project = self.project()?;
        teff_core::config::set(&self.home, &project, key, value, Target::Global)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// The row's own key, else the key of `/providers`.
    fn held(&self, id: &str, entry: Option<&ProviderEntry>) -> Option<Held> {
        let env = |name: &str| (self.env)(name);
        let row = judge_discover::row_key_id(id);
        if let Some((secret, from)) = keys::lookup_with(&row, &[], &env, &*self.vault) {
            return Some(Held { secret, from, own: true });
        }
        let vars = entry.map_or(&[][..], |e| e.key_env.as_slice());
        keys::lookup_with(id, vars, &env, &*self.vault)
            .map(|(secret, from)| Held { secret, from, own: false })
    }

    fn checks(&self) -> MutexGuard<'_, BTreeMap<String, Check>> {
        self.checked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note_checks(&self, settings: &Settings, deps: &Deps, tried: &[Tried]) {
        for one in tried {
            let failed = match &one.outcome {
                Outcome::Ok => None,
                Outcome::Failed(reason) => Some(reason.clone()),
                _ => continue,
            };
            let entry = entry_of(deps, settings, &one.provider);
            let key_tag = tag_of(self.held(&one.provider, entry.as_ref()).as_ref());
            self.checks().insert(one.provider.clone(), Check { key_tag, failed, at: one.at });
        }
    }

    /// The last check of `id` with its present key: this command's, else the session's, the cached choice or discovery.
    fn last_check(&self, id: &str, held: Option<&Held>, state: Option<&SourceState>, deps: &Deps) -> Option<Check> {
        let key_tag = tag_of(held);
        if let Some(check) = self.checks().get(id).filter(|c| c.key_tag == key_tag) {
            return Some(check.clone());
        }
        let check = |failed: Option<String>, at: Option<u64>| Some(Check { key_tag: key_tag.clone(), failed, at });
        let tried = state
            .and_then(SourceState::last)
            .and_then(|r| r.tried.into_iter().find(|t| t.provider == id));
        if let Some(tried) = tried {
            match tried.outcome {
                Outcome::Ok => return check(None, tried.at),
                Outcome::Failed(reason) => return check(Some(reason), tried.at),
                _ => {}
            }
        }
        if let Some(file) = judge_source::read_cache(&deps.cache_dir)
            && file.ok
            && file.provider == id
            && file.key_tag == key_tag
        {
            return check(None, Some(file.probed_at));
        }
        state?.discovery().found.into_iter().filter(|f| f.provider == id).find_map(|f| match f.state {
            judge_discover::State::Ok => check(None, f.checked_at),
            judge_discover::State::Rejected(reason) => check(Some(reason), f.checked_at),
            _ => None,
        })
    }
}

/// The name of a decision provider; the two OpenCode ids share one row.
fn label(id: &str, entry: Option<&ProviderEntry>) -> String {
    match id {
        "vercel" => "Vercel AI Gateway".into(),
        "cloudflare-ai-gateway" => "Cloudflare AI Gateway".into(),
        "tokenrouter" => "TokenRouter".into(),
        "openrouter" => "OpenRouter".into(),
        "google" => "Google".into(),
        "typesafe" => "TypeSafe".into(),
        "opencode" | "opencode-go" => "OpenCode".into(),
        _ => entry.map_or_else(|| id.to_string(), |e| e.name.clone()),
    }
}

/// The rows of the decision-provider list in its order: a name and the providers it stands for.
fn listed_rows() -> Vec<(String, Vec<ListedProvider>)> {
    let mut rows: Vec<(String, Vec<ListedProvider>)> = Vec::new();
    for provider in DecisionProviders::default().providers {
        let name = label(&provider.id, None);
        match rows.iter_mut().find(|(n, _)| *n == name) {
            Some((_, providers)) => providers.push(provider),
            None => rows.push((name, vec![provider])),
        }
    }
    rows
}

fn registry_of(deps: &Deps, settings: &Settings) -> Option<ProviderRegistry> {
    ProviderRegistry::from_catalogue(
        &deps.catalogue,
        &teff_core::providers::provider_settings(&settings.config),
    )
    .ok()
}

fn entry_of(deps: &Deps, settings: &Settings, id: &str) -> Option<ProviderEntry> {
    registry_of(deps, settings).and_then(|r| r.provider(id).cloned())
}

fn serves_jev(id: &str) -> bool {
    judge_source::jev_sources().iter().any(|s| s.provider == id)
}

fn tag_of(held: Option<&Held>) -> String {
    judge_source::key_tag(&[held.map_or("", |h| h.secret.expose())])
}

/// The source in use: the one the settings name, else the one the session resolved; none under `roles.judge`.
fn active_source(settings: &Settings, state: Option<&SourceState>) -> Option<String> {
    if !settings.workflow.judge_models().is_empty() {
        return None;
    }
    let named = settings.config.judge.provider.trim();
    if !named.is_empty() && named != "auto" {
        return Some(named.to_string());
    }
    let state = state?;
    state.in_use().map(|c| c.provider).or_else(|| {
        state.serving().filter(|s| s.as_str() == "google").map(|_| "google".to_string())
    })
}

/// `pick`, over the catalogue's models of a provider whose own list was never read.
fn with_bundled(pick: PickFn, deps: &Deps, id: &str) -> PickFn {
    let bundled: Vec<ListEntry> = deps.catalogue.provider(id).map_or_else(Vec::new, |p| {
        p.models.iter().map(|m| ListEntry { id: m.id.clone(), ..Default::default() }).collect()
    });
    Arc::new(move |family: Family, listed: &[ListEntry]| -> Option<Picked> {
        pick(family, if listed.is_empty() { bundled.as_slice() } else { listed })
    })
}

/// The check of a source with no Jev endpoint: discovery, told that it is the named one.
async fn discovered(deps: &Deps, settings: &Settings, id: &str, write_cache: bool) -> Resolution {
    let mut only = settings.clone();
    only.config.judge.provider = id.to_string();
    let mut inputs = deps.inputs(&only, Some(id.to_string()), true);
    inputs.write_cache = write_cache;
    let mut found = judge_discover::discover(&inputs).await.found;
    found.retain(|f| f.provider == id);
    let chosen = found
        .iter()
        .find(|f| f.state == judge_discover::State::Ok)
        .and_then(|f| f.picked.as_ref())
        .map(|p| Chosen { provider: id.to_string(), model: p.id.clone(), path: None });
    let outcome = match (&chosen, found.first()) {
        (Some(_), _) => Outcome::Ok,
        (None, None) => Outcome::Failed("no check was run".into()),
        (None, Some(row)) => match &row.state {
            judge_discover::State::Rejected(reason) => Outcome::Failed(reason.clone()),
            judge_discover::State::NoKey => Outcome::NoKey,
            judge_discover::State::Checking => Outcome::Failed(NO_MODEL.into()),
            _ if row.family.is_none() => Outcome::Failed("no decision endpoint is known for this provider".into()),
            _ => Outcome::Failed(UNSUPPORTED.into()),
        },
    };
    let tried = Tried {
        provider: id.to_string(),
        model: chosen.as_ref().map(|c| c.model.clone()),
        outcome,
        at: Some((deps.now)()),
    };
    Resolution { chosen, tried: vec![tried], why: Why::Pinned, cached: false }
}

fn describe_source(source: &KeySource) -> String {
    match source {
        KeySource::Env(var) => format!("env {var}"),
        other => format!("{other:?}")
            .split('(')
            .next()
            .unwrap_or_default()
            .to_lowercase(),
    }
}

fn age(now: u64, at: u64) -> String {
    let secs = now.saturating_sub(at);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// The decision model found in the provider's list, or why there is none.
fn model_line(deps: &Deps, provider: &ListedProvider) -> String {
    if provider.paths.is_empty() {
        return "No decision endpoint is known for this provider.".into();
    }
    let entries = judge_discover::listed(&deps.cache_dir, &provider.id);
    if entries.is_empty() {
        return "Its model list is not read yet.".into();
    }
    let found: Vec<Picked> = provider.paths.keys().filter_map(|f| (deps.pick)(*f, &entries)).collect();
    if found.is_empty() {
        return format!("{UNSUPPORTED}.");
    }
    let names: Vec<&str> = found.iter().map(|p| p.id.rsplit('/').next().unwrap_or(&p.id)).collect();
    format!("{}, found in this provider's list.", names.join(" and "))
}

/// The pane of a row: the key and whose it is, the model and the last check.
fn pane(held: Option<&Held>, model: &str, check: Option<&Check>, now: u64) -> String {
    let key = match held {
        Some(held) => format!(
            "Key: {} {}, {}.",
            describe_source(&held.from),
            keys::mask(held.secret.expose()),
            if held.own { "this row's own" } else { "the one of /providers" }
        ),
        None => "No key; ctrl+k sets one.".into(),
    };
    let when = |at: Option<u64>| at.map_or_else(String::new, |at| format!(", {}", age(now, at)));
    let last = match check {
        Some(Check { failed: None, at, .. }) => format!("Last check: ok{}.", when(*at)),
        Some(Check { failed: Some(reason), at, .. }) => format!("Last check failed: {reason}{}.", when(*at)),
        None => "Not checked yet.".into(),
    };
    format!("{key} {model} {last}")
}

/// What a probe told the user, as the one line each action prints.
struct Probed {
    resolution: Resolution,
}

impl Probed {
    fn chosen(&self) -> Option<&Chosen> {
        self.resolution.chosen.as_ref()
    }

    fn reason(&self) -> String {
        match self.resolution.tried.first().map(|t| &t.outcome) {
            Some(Outcome::Failed(reason)) => reason.clone(),
            Some(Outcome::NoKey) => "no key".into(),
            _ => "no valid reply".into(),
        }
    }
}

impl DecisionSource {
    /// A source whose model list was never read has it read now; a failure leaves it unread.
    async fn read_list(&self, settings: &Settings, deps: &Deps, id: &str) {
        if model_list::cached(&deps.cache_dir, id).is_some() {
            return;
        }
        let Some(entry) = entry_of(deps, settings, id) else {
            return;
        };
        let held = self.held(id, Some(&entry));
        if held.is_none() && !entry.local {
            return;
        }
        let timeout = Duration::from_millis(settings.config.judge.timeout_ms);
        let key = held.as_ref().map(|h| &h.secret);
        // the check that follows says what went wrong
        let _ = model_list::refresh(&deps.cache_dir, &entry, key, timeout, (deps.now)()).await;
    }

    /// Probes `id` alone. The cache is written only when the settings pin that source.
    async fn probe_one(&self, settings: &Settings, id: &str, write_cache: bool) -> Probed {
        let deps = (self.deps)();
        self.read_list(settings, &deps, id).await;
        let resolution = if serves_jev(id) {
            let pick = with_bundled(deps.pick.clone(), &deps, id);
            let mut inputs = deps.inputs(settings, Some(id.to_string()), true);
            inputs.write_cache = write_cache;
            inputs.pick = &pick;
            judge_source::probe_sources(&inputs).await
        } else {
            discovered(&deps, settings, id, write_cache).await
        };
        self.note_checks(settings, &deps, &resolution.tried);
        Probed { resolution }
    }

    /// Resolves under the settings now on disk, ignoring the cache, and uses the result.
    async fn refresh(&self, cx: &mut CommandCx<'_>) -> Option<Resolution> {
        let settings = self.settings().ok()?;
        let deps = (self.deps)();
        let pin = judge_source::pin_from(&settings);
        let resolution = judge_source::probe_sources(&deps.inputs(&settings, pin, true)).await;
        self.note_checks(&settings, &deps, &resolution.tried);
        judge_source::use_resolution(cx, &settings, &resolution, &deps);
        Some(resolution)
    }

    /// Builds the router from `resolution` and leaves `active` the source in use; Google has its own lane.
    fn put_to_use(&self, cx: &mut CommandCx<'_>, settings: &Settings, resolution: Resolution, active: Option<Chosen>) {
        let jev = active.clone().filter(|c| c.provider != "google");
        let set_here = jev.is_none() && settings.workflow.judge_models().is_empty();
        let resolution = Resolution { chosen: jev, ..resolution };
        judge_source::use_resolution(cx, settings, &resolution, &(self.deps)());
        if set_here && let Some(state) = cx.get::<SourceState>() {
            state.set_in_use(active);
        }
    }

    // [SOT:judge:active-after-save] The source in use stays; with none, the row just saved becomes it when its check passed.
    async fn refresh_reusing(&self, cx: &mut CommandCx<'_>, settings: &Settings, id: &str, known: &Resolution) {
        let state = cx.get::<SourceState>();
        let current = state.as_ref().and_then(|s| s.in_use());
        let chosen = match active_source(settings, state.as_deref()) {
            Some(kept) if kept != id => match current.filter(|c| c.provider == kept) {
                Some(current) => Some(current),
                // named with no model yet: only that one is checked, so `id` is not probed twice
                None => {
                    let pinned = settings.config.judge.provider.trim() == kept;
                    self.probe_one(settings, &kept, pinned).await.resolution.chosen
                }
            },
            _ => known.chosen.clone().or_else(|| current.filter(|c| c.provider == id)),
        };
        self.put_to_use(cx, settings, known.clone(), chosen);
    }

    /// Checks `id` after its key was saved and tells the user.
    async fn probe_and_report(&self, cx: &mut CommandCx<'_>, id: &str) {
        let Ok(settings) = self.settings() else {
            return complain(cx, "the configuration could not be read");
        };
        let state = cx.get::<SourceState>();
        let before = active_source(&settings, state.as_deref());
        let pinned_here = settings.config.judge.provider.trim() == id;
        let probed = self.probe_one(&settings, id, pinned_here).await;
        match (probed.chosen(), before) {
            (Some(chosen), Some(other)) if other != id => say(
                cx,
                &format!(
                    "probe ok: {} works; decisions still come from {}",
                    chosen.label(),
                    label(&other, None)
                ),
            ),
            (Some(chosen), _) => say(cx, &format!("probe ok: decisions from {}", chosen.label())),
            (None, _) => say(cx, &format!("probe failed: {}; the key is kept", probed.reason())),
        }
        self.refresh_reusing(cx, &settings, id, &probed.resolution).await;
    }

    /// `k`: stores the key through the vault, makes sure the provider has a section, probes.
    async fn set_key(&self, cx: &mut CommandCx<'_>, id: &str, typed: &str) {
        let typed = typed.trim();
        if typed.is_empty() {
            return complain(cx, "no key entered");
        }
        let Ok(settings) = self.settings() else {
            return complain(cx, "the configuration could not be read");
        };
        let Some(entry) = entry_of(&(self.deps)(), &settings, id) else {
            return complain(cx, &format!("provider `{id}` is not known"));
        };
        let secret = Secret::new(typed);
        let stored = match self.vault.set(id, &secret) {
            Ok(stored) => stored,
            Err(e) => {
                let hint = entry
                    .key_env
                    .first()
                    .map_or_else(String::new, |var| format!(" or set {var}"));
                return complain(
                    cx,
                    &format!("{e}; store the key in an environment variable instead{hint}"),
                );
            }
        };
        let needs_section = settings
            .config
            .providers
            .get(id)
            .is_none_or(|c| c.key_env.is_none());
        if needs_section && let Some(var) = entry.key_env.first() {
            if let Err(e) = self.write(&format!("providers.{id}.key_env"), var) {
                complain(cx, &e);
            } else {
                applied(cx);
            }
        }
        say(
            cx,
            &format!(
                "{} key saved ({}), {}",
                label(id, Some(&entry)),
                keys::mask(typed),
                stored.describe()
            ),
        );
        self.probe_and_report(cx, id).await;
    }

    /// `enter` and `/providers-decisions <id>`: probe first, save only on success or when the list is still unread.
    async fn use_source(&self, cx: &mut CommandCx<'_>, id: &str) {
        let Ok(settings) = self.settings() else {
            return complain(cx, "the configuration could not be read");
        };
        let probed = self.probe_one(&settings, id, true).await;
        let chosen = probed.chosen().cloned();
        if chosen.is_none() {
            let reason = probed.reason();
            // a list that could not be read yet is no failed check
            let unread = model_list::cached(&(self.deps)().cache_dir, id).is_none();
            if reason != NO_MODEL || !unread {
                let reason = if reason == NO_MODEL { UNSUPPORTED } else { &reason };
                return say(cx, &format!("Not saved: {reason}"));
            }
        }
        if let Err(e) = self.write("judge.provider", id) {
            return complain(cx, &format!("Not saved: {e}"));
        }
        applied(cx);
        let said = match &chosen {
            Some(chosen) => format!("Decisions now come from {} (saved to user config)", chosen.label()),
            None => format!(
                "Decisions will come from {} once its model list is read (saved to user config)",
                label(id, None)
            ),
        };
        say(cx, &said);
        if !settings.workflow.judge_models().is_empty() {
            say(cx, "note: workflow.roles.judge is set and wins over this source");
        }
        let settings = self.settings().unwrap_or(settings);
        self.put_to_use(cx, &settings, probed.resolution, chosen);
    }

    /// `/providers-decisions auto`.
    async fn use_auto(&self, cx: &mut CommandCx<'_>) {
        if let Err(e) = self.write("judge.provider", "auto") {
            return complain(cx, &format!("Not saved: {e}"));
        }
        applied(cx);
        say(cx, "Decisions source is the automatic order (saved to user config)");
        match self.refresh(cx).await.and_then(|r| r.chosen) {
            Some(chosen) => say(cx, &format!("probe ok: decisions from {}", chosen.label())),
            None => say(cx, "no source works yet: press ctrl+k on a source to set its key"),
        }
    }

    /// The menu: one row per decision provider; reads settings, keys and the cache, makes no request.
    fn open(&self, cx: &mut CommandCx<'_>, selected: Option<String>) {
        let settings = match self.settings() {
            Ok(s) => s,
            Err(e) => return complain(cx, &e),
        };
        let deps = (self.deps)();
        let registry = registry_of(&deps, &settings);
        let entry = |id: &str| registry.as_ref().and_then(|r| r.provider(id));
        let state = cx.get::<SourceState>();
        let in_use = state.as_ref().and_then(|s| s.in_use());
        let now = unix_now();
        let explicit = !settings.workflow.judge_models().is_empty();
        let used = active_source(&settings, state.as_deref());
        // [SOT:tui:decision-row] a name and one state; the rest is the pane
        let rows = listed_rows()
            .into_iter()
            .filter_map(|(name, providers)| {
                // the provider a shared row stands for: the one in use, else the first with a key
                let at = providers
                    .iter()
                    .position(|p| used.as_ref() == Some(&p.id))
                    .or_else(|| providers.iter().position(|p| self.held(&p.id, entry(&p.id)).is_some()))
                    .unwrap_or(providers.len().saturating_sub(1));
                let provider = providers.get(at)?;
                let id = provider.id.as_str();
                let held = self.held(id, entry(id));
                let check = self.last_check(id, held.as_ref(), state.as_deref(), &deps);
                let refused = check.as_ref().is_some_and(|c| c.failed.as_deref() == Some("auth"));
                let word = if held.is_none() && !entry(id).is_some_and(|e| e.local) {
                    "no key"
                } else if refused {
                    "key not accepted"
                } else if used.as_deref() == Some(id) {
                    "active"
                } else {
                    "connected"
                };
                let mut help = pane(held.as_ref(), &model_line(&deps, provider), check.as_ref(), now);
                if explicit {
                    help.push_str(" Decisions come from roles.judge.");
                }
                let mut row = menu_row(id, vec![name, word.to_string()]);
                row.help = Some(help);
                if word == "active" {
                    row.mark = RowMark::On;
                }
                Some(row)
            })
            .collect();
        let footer = if explicit {
            "in use: set in roles.judge".to_string()
        } else if let Some(chosen) = in_use.filter(|c| used.as_ref() == Some(&c.provider)) {
            format!("in use: {}", chosen.label())
        } else if let Some(id) = &used {
            format!("in use: {}", label(id, None))
        } else {
            "no source in use yet; ctrl+k sets a key".to_string()
        };
        let active = state.as_ref().map(|state| {
            let panel_rows = source_rows(
                &state.report(),
                state.serving(),
                &|_| (0, 0),
            );
            let chosen = panel_rows
                .iter()
                .find(|row| row.serving)
                .or_else(|| panel_rows.iter().find(|row| row.state == LaneState::Ok));
            let Some(chosen) = chosen else {
                return "Active source: none (rules and fallbacks answer)".to_string();
            };
            let detail = match panel_rows.iter().find(|row| row.source != chosen.source) {
                Some(row) => match &row.state {
                    LaneState::Open { reason, .. } => format!("{} unavailable: {reason}", row.source.as_str()),
                    LaneState::Probe => format!("{} probing", row.source.as_str()),
                    LaneState::NotConfigured => format!("{} not configured", row.source.as_str()),
                    LaneState::Ok => format!("{} ok", row.source.as_str()),
                },
                None => "rules and fallbacks answer".to_string(),
            };
            format!("Active source: {} ({detail})", chosen.source.as_str())
        });
        if let Some(active) = active {
            say(cx, &active);
        }
        open_menu(
            cx,
            "providers-decisions",
            Menu {
                menu: MENU.into(),
                title: TITLE.into(),
                columns: ["source", "state"].into_iter().map(String::from).collect(),
                rows,
                keys: vec![
                    menu_key("enter", "use"),
                    menu_key_prompt(
                        "k",
                        "key",
                        MenuPrompt {
                            label: "API key for {cell:0} (hidden)".into(),
                            initial: String::new(),
                            secret: true,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key("esc", "close"),
                ],
                footer: Some(footer),
                selected,
                ..Menu::default()
            },
        );
    }
}

impl Command for DecisionSource {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let words: Vec<&str> = args.split_whitespace().collect();
            let table = judge_source::jev_sources();
            match words.as_slice() {
                [] => self.open(cx, None),
                ["auto"] => self.use_auto(cx).await,
                [id] if table.iter().any(|s| s.provider == *id) => self.use_source(cx, id).await,
                _ => complain(cx, &format!("usage: {USAGE}")),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu != MENU {
                return;
            }
            let row = act.row.clone();
            match (act.key.as_str(), row) {
                ("k", Some(id)) => {
                    let typed = act.input.clone().unwrap_or_default();
                    self.set_key(cx, &id, &typed).await;
                    self.open(cx, Some(id));
                }
                ("enter", Some(id)) => {
                    self.use_source(cx, &id).await;
                    self.open(cx, Some(id));
                }
                _ => {}
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::Duration;

    use serde_json::json;
    use teff_core::judge_discover::PickFn;
    use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
    use teff_core::session::Approvals;
    use teff_core::testing::{ScriptedProvider, engine_with, test_home};
    use teff_provider::catalogue::Catalogue;
    use teff_provider::decision_family::ListEntry;
    use teff_provider::decisions::{DecisionsData, Family, Picked};
    use teff_provider::keys::{KeyStore, Stored};
    use teff_provider::model_list::ListFile;
    use teff_provider::probe::CapabilityFile;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    const PROBE: &str = r#"{"model":"judge","answers":{"q0":{"type":"choice","probabilities":{"0_blue":0.9,"1_green":0.1}},"q1":{"type":"noul","noul":0.9}},"usage":{"input_tokens":10,"output_tokens":1,"cost":0.00001}}"#;
    const LONG_KEY: &str = "sk-or-v1-0123456789abcdef0123456789abWXYZ";
    const TYPED: &str = "ts-typed-secret-key-abcdef0123456789QRST";

    #[derive(Default)]
    struct FakeVault(Mutex<BTreeMap<String, String>>);

    impl KeyStore for FakeVault {
        fn get(&self, provider: &str) -> Option<String> {
            self.0.lock().unwrap().get(provider).cloned()
        }
    }

    impl KeyVault for FakeVault {
        fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
            self.0
                .lock()
                .unwrap()
                .insert(provider.into(), key.expose().into());
            Ok(Stored::Keychain)
        }
        fn delete(&self, provider: &str) -> Result<bool, String> {
            Ok(self.0.lock().unwrap().remove(provider).is_some())
        }
        fn stored_ids(&self) -> Vec<String> {
            self.0.lock().unwrap().keys().cloned().collect()
        }
    }

    /// One server for the three providers: status 200 answers the probe, anything else refuses it.
    async fn serve(status: Arc<AtomicU16>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (status, log) = (status.clone(), log.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let head_end = loop {
                        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(str::to_string)
                        })
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    while buf.len() < head_end + length {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    log.lock().unwrap().push(head);
                    let code = status.load(Ordering::SeqCst);
                    let body = if code == 200 { PROBE } else { "{}" };
                    let reply = format!(
                        "HTTP/1.1 {code} Canned\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (base, seen)
    }

    /// The highest `<family>[-<digits.dots>]` or `-latest` id of the list.
    fn fake_pick() -> PickFn {
        Arc::new(|family: Family, entries: &[ListEntry]| -> Option<Picked> {
            entries
                .iter()
                .filter_map(|e| {
                    let tail = e.id.rsplit('/').next()?.to_ascii_lowercase();
                    let tail = tail.strip_prefix(family.as_str())?;
                    let version = match tail {
                        "" | "-latest" => "",
                        t => t.strip_prefix('-').filter(|v| v.split('.').all(|p| p.parse::<u32>().is_ok()))?,
                    };
                    Some(Picked { id: e.id.clone(), family, version: version.to_string(), alias: tail == "-latest" })
                })
                .max_by_key(|p| p.version.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
        })
    }

    /// The cached model list of each provider the picks read.
    fn write_lists(cache_dir: &std::path::Path) {
        for (id, model) in [("openrouter", "typesafe/jev-1.14"), ("vercel", "typesafe-ai/jev"), ("typesafe", "jev-latest")] {
            let file = ListFile { fetched_at: 1, models: vec![model.to_string()] };
            teff_provider::model_list::write(cache_dir, id, &file).unwrap();
        }
    }

    fn catalogue(base: &str) -> Catalogue {
        let providers: Vec<_> = [
            ("openrouter", "OpenRouter", "OPENROUTER_API_KEY"),
            ("vercel", "Vercel AI Gateway", "AI_GATEWAY_API_KEY"),
            ("typesafe", "TypeSafe", "TYPESAFE_API_KEY"),
        ]
        .iter()
        .map(|(id, name, var)| {
            json!({"id": id, "name": name, "base_url": base, "key_env": [var],
                "format": "chat_completions", "local": false, "models": []})
        })
        .collect();
        serde_json::from_value(json!({"source": "fixture", "providers": providers})).unwrap()
    }

    struct Session {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        front: FrontEnd,
        handle: teff_core::session::SessionHandle,
        vault: Arc<FakeVault>,
        status: Arc<AtomicU16>,
        seen: Arc<Mutex<Vec<String>>>,
        state: Arc<Mutex<Option<Arc<SourceState>>>>,
    }

    async fn next(front: &mut FrontEnd) -> Event {
        tokio::time::timeout(Duration::from_secs(60), front.events.recv())
            .await
            .expect("timed out waiting for an event")
            .expect("the event channel closed")
    }

    async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            let event = next(front).await;
            let done = stop(&event);
            out.push(event);
            if done {
                return out;
            }
        }
    }

    impl Session {
        async fn new(env_keys: &'static [(&'static str, &'static str)], status: u16) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("proj");
            std::fs::create_dir_all(&root).unwrap();
            let home = TeffHome::at(test_home(&root));
            write_lists(&home.cache());
            let vault = Arc::new(FakeVault::default());
            let status = Arc::new(AtomicU16::new(status));
            let (base, seen) = serve(status.clone()).await;
            let env: EnvFn = Arc::new(move |name| {
                env_keys
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_string())
            });
            let dyn_vault: Vault = vault.clone();
            let deps: DepsFn = {
                let (home, vault, env) = (home.clone(), dyn_vault.clone(), env.clone());
                Arc::new(move || Deps {
                    catalogue: catalogue(&base),
                    caps: CapabilityFile::default(),
                    data: DecisionsData::default(),
                    cache_dir: home.cache(),
                    key: key_fn(vault.clone(), env.clone()),
                    row_key: Arc::new(|_| None),
                    pick: fake_pick(),
                    now: Arc::new(unix_now),
                })
            };
            let state = Arc::new(Mutex::new(None));
            let (slot, launch) = (state.clone(), root.clone());
            let (mut front, handle) = engine_with(
                &root,
                ScriptedProvider::new(vec![]),
                Approvals::Interactive,
                move |b| {
                    *slot.lock().unwrap() = b.get::<SourceState>();
                    let registry = b.get::<Registry>().expect("the registry");
                    registry.register(Arc::new(DecisionSource::new(
                        home, launch, dyn_vault, env, deps,
                    )));
                },
            );
            until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
            Session {
                _tmp: tmp,
                root,
                front,
                handle,
                vault,
                status,
                seen,
                state,
            }
        }

        /// Everything emitted before the engine reports an unknown command.
        async fn fence(&mut self) -> Vec<Event> {
            self.front
                .ops
                .send(Op::SlashCommand {
                    name: "zz-sentinel".into(),
                    args: String::new(),
                })
                .await
                .unwrap();
            let mut events = until(
                &mut self.front,
                |e| matches!(e, Event::Error { message } if message.contains("zz-sentinel")),
            )
            .await;
            events.pop();
            events
        }

        async fn command(&mut self, args: &str) -> Vec<Event> {
            self.front
                .ops
                .send(Op::SlashCommand {
                    name: "providers-decisions".into(),
                    args: args.into(),
                })
                .await
                .unwrap();
            self.fence().await
        }

        async fn menu(&mut self, row: &str, key: &str, input: Option<&str>) -> Vec<Event> {
            self.front
                .ops
                .send(Op::MenuAction {
                    menu: MENU.into(),
                    row: Some(row.into()),
                    key: key.into(),
                    input: input.map(str::to_owned),
                })
                .await
                .unwrap();
            self.fence().await
        }

        fn config_file(&self) -> PathBuf {
            test_home(&self.root).join("config.toml")
        }

        fn config(&self) -> String {
            std::fs::read_to_string(self.config_file()).unwrap_or_default()
        }

        fn in_use(&self) -> Option<String> {
            self.state
                .lock()
                .unwrap()
                .as_ref()?
                .in_use()
                .map(|c| c.label())
        }

        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }

        async fn finish(mut self) {
            self.front.ops.send(Op::Shutdown).await.unwrap();
            until(&mut self.front, |e| matches!(e, Event::SessionEnded)).await;
            self.handle.wait().await.unwrap();
        }
    }

    fn lines(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Text {
                    kind: TextKind::Finding,
                    text,
                    done: true,
                } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Error { message } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    fn menu_of(events: &[Event]) -> &Event {
        events
            .iter()
            .rev()
            .find(|e| matches!(e, Event::Menu { menu, .. } if menu == MENU))
            .unwrap_or_else(|| panic!("no {MENU} menu: {events:?}"))
    }

    /// What row `id` shows besides its name: one state word.
    fn state_of(event: &Event, id: &str) -> Vec<String> {
        let Event::Menu { rows, .. } = event else {
            return Vec::new();
        };
        let row = rows.iter().find(|r| r.key == id).unwrap_or_else(|| panic!("no row {id}: {rows:?}"));
        row.cells.iter().skip(1).chain(row.hint.iter()).filter(|t| !t.is_empty()).cloned().collect()
    }

    const TS_ENV: &[(&str, &str)] = &[("TYPESAFE_API_KEY", "ts-from-environment-0123456789")];

    #[tokio::test(flavor = "multi_thread")]
    async fn a_saved_key_probes_the_source_once_and_the_refresh_reuses_that_result() {
        let mut s = Session::new(&[], 200).await;
        s.command("").await;
        let out = s.menu("typesafe", "k", Some(TYPED)).await;
        assert!(lines(&out).contains(&"probe ok: decisions from typesafe/jev-latest".to_string()), "{:?}", lines(&out));
        assert_eq!(s.requests().len(), 1, "one probe request: {:?}", s.requests());
        assert_eq!(s.in_use().as_deref(), Some("typesafe/jev-latest"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_menu_has_a_row_per_source_with_its_name_and_one_state() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", LONG_KEY)], 200).await;
        let opened = s.command("").await;
        let menu = menu_of(&opened);
        let Event::Menu { keys, rows, .. } = menu else {
            unreachable!()
        };
        let names: Vec<&str> = keys.iter().map(|k| k.key.trim_start_matches("ctrl+")).collect();
        assert_eq!(names, ["enter", "k", "esc"]);
        assert!(keys[1].prompt.as_ref().unwrap().secret, "the key is typed hidden");
        for (id, name) in [("openrouter", "OpenRouter"), ("vercel", "Vercel AI Gateway"), ("typesafe", "TypeSafe")] {
            assert!(rows.iter().any(|r| r.key == id && r.cells[0] == name), "{name}: {rows:?}");
        }
        assert_eq!(state_of(menu, "openrouter"), ["connected"]);
        assert_eq!(state_of(menu, "vercel"), ["no key"]);
        assert_eq!(state_of(menu, "typesafe"), ["no key"]);
        assert!(
            !format!("{opened:?}").contains(LONG_KEY),
            "the key never reaches the front end"
        );
        assert!(s.requests().is_empty(), "opening the menu probes nothing");

        let picked = s.menu("openrouter", "enter", None).await;
        assert_eq!(state_of(menu_of(&picked), "openrouter"), ["active"]);
        assert_eq!(s.in_use().as_deref(), Some("openrouter/typesafe/jev-1.14"));
        let again = s.command("").await;
        assert_eq!(state_of(menu_of(&again), "openrouter"), ["active"]);
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn k_stores_the_key_adds_the_section_probes_and_prints_the_sentence() {
        let mut s = Session::new(&[], 200).await;
        s.command("").await;
        let out = s.menu("typesafe", "k", Some(TYPED)).await;
        assert_eq!(s.vault.get("typesafe").as_deref(), Some(TYPED));
        let config = s.config();
        assert!(config.contains("[providers.typesafe]"), "{config}");
        assert!(config.contains("key_env = \"TYPESAFE_API_KEY\""), "{config}");
        let said = lines(&out);
        assert!(
            said.contains(&format!(
                "TypeSafe key saved ({}), stored the key in the OS keychain",
                keys::mask(TYPED)
            )),
            "{said:?}"
        );
        assert!(
            said.contains(&"probe ok: decisions from typesafe/jev-latest".to_string()),
            "{said:?}"
        );
        let sent = s.requests();
        assert!(
            !sent.is_empty() && sent.iter().all(|r| r.starts_with("POST /v1/systemone")),
            "{sent:?}"
        );
        assert!(
            sent[0]
                .to_lowercase()
                .contains(&format!("bearer {}", TYPED.to_lowercase()))
        );
        for event in &out {
            let shown = format!("{event:?}");
            assert!(!shown.contains(TYPED), "the typed key is in an event: {shown}");
        }
        assert_eq!(state_of(menu_of(&out), "typesafe"), ["active"]);
        assert_eq!(s.in_use().as_deref(), Some("typesafe/jev-latest"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn k_keeps_the_key_when_the_probe_fails_and_an_empty_key_stores_nothing() {
        let mut s = Session::new(&[], 401).await;
        s.command("").await;
        let out = s.menu("vercel", "k", Some(TYPED)).await;
        assert_eq!(s.vault.get("vercel").as_deref(), Some(TYPED));
        assert!(
            lines(&out).contains(&"probe failed: auth; the key is kept".to_string()),
            "{:?}",
            lines(&out)
        );
        assert!(s.in_use().is_none());
        assert!(!format!("{out:?}").contains(TYPED));
        assert_eq!(state_of(menu_of(&out), "vercel"), ["key not accepted"]);
        let empty = s.menu("openrouter", "k", Some("   ")).await;
        assert_eq!(errors(&empty), ["no key entered"]);
        assert!(s.vault.get("openrouter").is_none());
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn enter_on_a_failing_source_writes_nothing() {
        let mut s = Session::new(TS_ENV, 401).await;
        s.command("").await;
        let out = s.menu("typesafe", "enter", None).await;
        assert!(lines(&out).contains(&"Not saved: auth".to_string()), "{:?}", lines(&out));
        assert!(!s.config().contains("provider = "), "{}", s.config());
        assert!(s.in_use().is_none());
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn enter_on_a_good_source_saves_it_and_auto_writes_auto() {
        let mut s = Session::new(TS_ENV, 200).await;
        s.command("").await;
        let out = s.menu("typesafe", "enter", None).await;
        assert!(
            lines(&out).contains(&"Decisions now come from typesafe/jev-latest (saved to user config)".to_string()),
            "{:?}",
            lines(&out)
        );
        assert!(
            s.config().contains("provider = \"typesafe\""),
            "{}",
            s.config()
        );
        assert_eq!(s.in_use().as_deref(), Some("typesafe/jev-latest"));
        let auto = s.command("auto").await;
        assert!(
            s.config().contains("provider = \"auto\""),
            "{}",
            s.config()
        );
        assert!(!s.config().contains("\"typesafe\""));
        assert!(
            lines(&auto).iter().any(|l| l.contains("automatic order")),
            "{:?}",
            lines(&auto)
        );
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_typed_form_probes_first_and_an_unknown_id_prints_the_usage() {
        let mut s = Session::new(TS_ENV, 200).await;
        let unknown = s.command("nowhere").await;
        assert_eq!(
            errors(&unknown),
            ["/providers-decisions does not take \"nowhere\". It takes: auto, vercel, openrouter, typesafe, opencode-go, opencode."]
        );
        assert!(s.requests().is_empty());
        let no_key = s.command("vercel").await;
        assert!(lines(&no_key).contains(&"Not saved: no key".to_string()));
        assert!(!s.config().contains("provider = "));
        let good = s.command("typesafe").await;
        assert!(lines(&good).contains(&"Decisions now come from typesafe/jev-latest (saved to user config)".to_string()));
        assert!(s.config().contains("provider = \"typesafe\""));
        s.status.store(401, Ordering::SeqCst);
        let failing = s.command("typesafe").await;
        assert!(lines(&failing).contains(&"Not saved: auth".to_string()));
        let auto = s.command("auto").await;
        assert!(
            s.config().contains("provider = \"auto\""),
            "{:?}",
            lines(&auto)
        );
        s.finish().await;
    }
}
