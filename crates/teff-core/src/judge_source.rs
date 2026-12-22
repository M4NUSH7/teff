//! Which provider serves typed decisions: probe the sources in order, cache the answer, wire the judge.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use teff_gate::ask::{AnswerSink, Asker};
use teff_gate::judge::JudgeMode;
use teff_provider::catalogue::Catalogue;
use teff_provider::decisions::{
    DecisionProviders, DecisionSource, DecisionsClient, DecisionsData, Family, probe, resolve_url,
};
use teff_provider::gemini_decision::GeminiClient;
use teff_provider::model_list;
use teff_provider::probe::{CAPABILITIES_FILE, CapabilityFile};
use teff_provider::provider::is_decisions;
use teff_provider::{ProviderEntry, Registry, Secret};
use tokio::runtime::Handle;
use tokio::sync::Notify;

use crate::config::{self, ProjectRef, Settings, TeffHome};
use crate::engine::EngineBuilder;
use crate::gate::DecisionSink;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::judge_avail::Lane;
use crate::judge_band::band_for_source;
use crate::judge_cache::{AnswerCache, DbAnswerCache};
use crate::judge_dispatch::DispatchCfg;
use crate::judge_discover::{self, Discovery, Found, PickFn};
use crate::judge_gemini::GeminiTransport;
use crate::judge_router::{LaneInfo, LaneReport, RouterCfg, SourcePref, SourceRouter, unreachable_notice};
use crate::judge_transport::{JevTransport, Source};
use crate::session::Prepared;

pub const CACHE_FILE: &str = "decision-source.json";
/// A cached success is used without a probe for this long.
pub const OK_TTL_S: u64 = 24 * 60 * 60;
/// A cached failure is used without a probe for this long.
pub const FAIL_TTL_S: u64 = 10 * 60;
/// The longest a prompt waits for the session's first resolution.
const FIRST_WAIT: Duration = Duration::from_secs(20);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
pub const NO_SOURCE_WARNING: &str = "no decision source works: run /providers-decisions";
/// The reason of a source whose list has no model to ask.
const NO_MODEL: &str = "no model to probe";

/// How one source fared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Failed(String),
    NoKey,
    Skipped,
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Outcome::Ok => f.write_str("ok"),
            Outcome::Failed(reason) => write!(f, "failed: {reason}"),
            Outcome::NoKey => f.write_str("no key"),
            Outcome::Skipped => f.write_str("skipped"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tried {
    pub provider: String,
    pub model: Option<String>,
    pub outcome: Outcome,
    /// Unix seconds of the probe this outcome comes from.
    pub at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub provider: String,
    pub model: String,
    pub path: Option<String>,
}

impl Chosen {
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

/// Why the result is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A non-empty `workflow.roles.judge` list wins: nothing is probed.
    Explicit,
    /// `judge.provider` names one source: no fall through.
    Pinned,
    Auto,
}

#[derive(Debug, Clone)]
pub struct Resolution {
    pub chosen: Option<Chosen>,
    pub tried: Vec<Tried>,
    pub why: Why,
    /// The answer came from `cache/decision-source.json`, not a probe.
    pub cached: bool,
}

/// The Jev choice of `cache/decision-source.json`; it holds a hash tag of the key, never the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheFile {
    pub provider: String,
    pub model: String,
    pub path: Option<String>,
    pub ok: bool,
    pub probed_at: u64,
    pub key_tag: String,
    pub pinned: bool,
}

/// One probe of one model, kept for `OK_TTL_S` or `FAIL_TTL_S`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Probe {
    pub provider: String,
    pub id: String,
    pub ok: bool,
    pub reason: Option<String>,
    pub at: u64,
    pub key_tag: String,
}

impl Probe {
    pub(crate) fn fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.at) < if self.ok { OK_TTL_S } else { FAIL_TTL_S }
    }
}

/// `cache/decision-source.json`: what was found, the probes and the choice; `found` marks the shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Book {
    pub found: Vec<Found>,
    pub probes: Vec<Probe>,
    #[serde(flatten)]
    pub choice: Option<CacheFile>,
}

impl Book {
    pub(crate) fn probe_of(&self, provider: &str, id: &str, key_tag: &str) -> Option<&Probe> {
        self.probes.iter().find(|p| p.provider == provider && p.id == id && p.key_tag == key_tag)
    }

    pub(crate) fn keep(&mut self, probe: Probe) {
        self.probes.retain(|p| p.provider != probe.provider || p.id != probe.id);
        self.probes.push(probe);
    }
}

pub type KeyFn = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

/// Everything a resolution reads besides the settings; tests supply fakes.
#[derive(Clone)]
pub struct Deps {
    pub catalogue: Catalogue,
    pub caps: CapabilityFile,
    pub data: DecisionsData,
    pub cache_dir: PathBuf,
    /// The key of `/providers`.
    pub key: KeyFn,
    /// The key typed on the decision-provider row; it comes first.
    pub row_key: KeyFn,
    pub pick: PickFn,
    pub now: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl Deps {
    pub fn real(home: &TeffHome) -> Self {
        let cache_dir = home.cache();
        Deps {
            catalogue: teff_provider::probe::effective_catalogue(&cache_dir),
            caps: CapabilityFile::load(&cache_dir.join(CAPABILITIES_FILE)),
            data: DecisionsData::default(),
            cache_dir,
            key: Arc::new(|e| teff_provider::keys::lookup(&e.id, &e.key_env).map(|(key, _)| key)),
            row_key: Arc::new(|e| {
                teff_provider::keys::lookup(&judge_discover::row_key_id(&e.id), &[]).map(|(key, _)| key)
            }),
            pick: judge_discover::default_pick(),
            now: Arc::new(unix_now),
        }
    }

    pub fn inputs<'a>(
        &'a self,
        settings: &'a Settings,
        pin: Option<String>,
        force: bool,
    ) -> Inputs<'a> {
        Inputs {
            settings,
            catalogue: &self.catalogue,
            data: &self.data,
            caps: &self.caps,
            cache_dir: &self.cache_dir,
            key: &*self.key,
            row_key: &*self.row_key,
            pick: &self.pick,
            now: (self.now)(),
            force,
            write_cache: true,
            pin,
        }
    }
}

pub struct Inputs<'a> {
    pub settings: &'a Settings,
    pub catalogue: &'a Catalogue,
    pub data: &'a DecisionsData,
    pub caps: &'a CapabilityFile,
    pub cache_dir: &'a Path,
    pub key: &'a (dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync),
    pub row_key: &'a (dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync),
    pub pick: &'a PickFn,
    /// Unix seconds.
    pub now: u64,
    /// Ignore the cache and probe.
    pub force: bool,
    /// Record the result in `cache/decision-source.json`; off for a probe of a source the settings do not use.
    pub write_cache: bool,
    /// The one source to probe, with no fall through; `None` is the table order.
    pub pin: Option<String>,
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The first 8 hex characters of the SHA-256 of the keys (joined by a NUL): a changed key is noticed without storing it.
pub fn key_tag(keys: &[&str]) -> String {
    let mut hash = Sha256::new();
    for (n, key) in keys.iter().enumerate() {
        if n > 0 {
            hash.update([0u8]);
        }
        hash.update(key.as_bytes());
    }
    hash.finalize()
        .iter()
        .take(4)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The providers of the list that serve Jev, in the list's order, with no model yet.
pub fn jev_sources() -> Vec<DecisionSource> {
    DecisionProviders::default()
        .providers
        .into_iter()
        .filter_map(|p| {
            let path = p.paths.get(&Family::Jev)?.clone();
            Some(DecisionSource { provider: p.id, model: None, path: Some(path) })
        })
        .collect()
}

/// The source `judge.provider` pins; `auto` or an id that serves no Jev is no pin.
pub fn pin_from(settings: &Settings) -> Option<String> {
    let named = settings.config.judge.provider.trim();
    jev_sources().into_iter().find(|s| s.provider == named).map(|s| s.provider)
}

/// An unreadable file, or one of an older shape, reads as empty and is replaced.
pub(crate) fn read_book(cache_dir: &Path) -> Book {
    std::fs::read(cache_dir.join(CACHE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub(crate) fn write_book(cache_dir: &Path, book: &Book) {
    let Ok(text) = serde_json::to_string(book) else {
        return;
    };
    let path = cache_dir.join(CACHE_FILE);
    let tmp = path.with_extension("tmp");
    let written = std::fs::create_dir_all(cache_dir)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub fn read_cache(cache_dir: &Path) -> Option<CacheFile> {
    read_book(cache_dir).choice
}

/// A source the table lists, its provider entry when the registry has it, and its key.
struct Scoped {
    source: DecisionSource,
    entry: Option<ProviderEntry>,
    key: Option<Secret>,
}

impl Scoped {
    fn usable(&self) -> bool {
        self.entry
            .as_ref()
            .is_some_and(|e| e.local || self.key.is_some())
    }

    fn tag(&self) -> String {
        key_tag(&[self.key.as_ref().map_or("", |k| k.expose())])
    }
}

fn scope(i: &Inputs<'_>) -> Vec<Scoped> {
    let pref = pref_of(&i.settings.config.judge.source);
    if pref == SourcePref::Google {
        return Vec::new();
    }
    let registry = Registry::from_catalogue(
        i.catalogue,
        &crate::providers::provider_settings(&i.settings.config),
    )
    .ok();
    let mut sources = jev_sources();
    let only = i.pin.as_deref().or_else(|| judge_discover::named(i.settings));
    if i.pin.is_none()
        && let Some(registry) = &registry
    {
        let mut custom: Vec<&ProviderEntry> = registry
            .providers()
            .filter(|e| {
                is_decisions(e)
                    && !(pref == SourcePref::Jev
                        && crate::judge_transport::source_of(&e.id) == Source::Google)
                    && !sources.iter().any(|s| s.provider == e.id)
                    && judge_discover::key_of(e, i.key, i.row_key).1.is_some()
            })
            .collect();
        custom.sort_by(|a, b| a.id.cmp(&b.id));
        let added: Vec<DecisionSource> = custom
            .into_iter()
            .map(|e| DecisionSource {
                provider: e.id.clone(),
                model: e.models.first().map(|m| m.id.clone()),
                path: i
                    .settings
                    .config
                    .providers
                    .get(&e.id)
                    .and_then(|s| s.decisions_path.clone()),
            })
            .collect();
        sources.extend(added);
    }
    if let Some(id) = only {
        sources.retain(|s| s.provider == id);
    }
    sources
        .into_iter()
        .map(|source| {
            let entry = registry
                .as_ref()
                .and_then(|r| r.provider(&source.provider))
                .cloned();
            let key = entry.as_ref().and_then(|e| judge_discover::key_of(e, i.key, i.row_key).0);
            Scoped { source, entry, key }
        })
        .collect()
}

/// Whether any provider that `scope` lists for Jev (the bundled table, or a `decisions` entry) has a key.
pub fn jev_configured(registry: &Registry, has_key: &dyn Fn(&ProviderEntry) -> bool) -> bool {
    jev_sources()
        .iter()
        .filter_map(|source| registry.provider(&source.provider))
        .any(has_key)
        || registry.providers().any(|entry| is_decisions(entry) && has_key(entry))
}

fn all_tag(scoped: &[Scoped]) -> String {
    let keys: Vec<&str> = scoped
        .iter()
        .filter_map(|s| s.key.as_ref().map(Secret::expose))
        .collect();
    key_tag(&keys)
}

/// What a source that was not probed reports: no key, or skipped (not in the registry, or a winner came first).
fn idle(s: &Scoped) -> Outcome {
    match (&s.entry, s.usable()) {
        (Some(_), false) => Outcome::NoKey,
        _ => Outcome::Skipped,
    }
}

fn untouched(scoped: &[Scoped]) -> Vec<Tried> {
    scoped
        .iter()
        .map(|s| Tried {
            provider: s.source.provider.clone(),
            model: s.source.model.clone(),
            outcome: idle(s),
            at: None,
        })
        .collect()
}

/// The list of `s` holds a later model than `held`, and no recent probe refused it.
fn later_is_due(i: &Inputs<'_>, s: &Scoped, held: &str) -> bool {
    if s.source.model.is_some() {
        return false;
    }
    let listed = judge_discover::listed(i.cache_dir, &s.source.provider);
    let Some(picked) = (i.pick)(Family::Jev, &listed) else {
        return false;
    };
    picked.id != held
        && !read_book(i.cache_dir)
            .probe_of(&s.source.provider, &picked.id, &s.tag())
            .is_some_and(|p| !p.ok && p.fresh(i.now))
}

/// The cached answer when it is still good: no probe is made.
fn cached(i: &Inputs<'_>, scoped: &[Scoped]) -> Option<Resolution> {
    if i.force {
        return None;
    }
    let file = read_cache(i.cache_dir)?;
    let why = if i.pin.is_some() { Why::Pinned } else { Why::Auto };
    if file.pinned != i.pin.is_some() || i.pin.as_ref().is_some_and(|pin| *pin != file.provider) {
        return None;
    }
    let age = i.now.saturating_sub(file.probed_at);
    if file.ok {
        let scoped_one = scoped.iter().find(|s| s.source.provider == file.provider)?;
        let model_fits = scoped_one
            .source
            .model
            .as_ref()
            .is_none_or(|m| *m == file.model);
        if age >= OK_TTL_S
            || !scoped_one.usable()
            || !model_fits
            || scoped_one.tag() != file.key_tag
            || later_is_due(i, scoped_one, &file.model)
        {
            return None;
        }
        let mut tried = untouched(scoped);
        for t in &mut tried {
            if t.provider == file.provider {
                t.outcome = Outcome::Ok;
                t.model = Some(file.model.clone());
                t.at = Some(file.probed_at);
            }
        }
        Some(Resolution {
            chosen: Some(Chosen {
                provider: file.provider,
                model: file.model,
                path: file.path,
            }),
            tried,
            why,
            cached: true,
        })
    } else {
        if age >= FAIL_TTL_S || file.key_tag != all_tag(scoped) {
            return None;
        }
        let mut tried = untouched(scoped);
        for t in tried.iter_mut().filter(|t| t.outcome == Outcome::Skipped) {
            t.outcome = Outcome::Failed("failed a moment ago".into());
            t.at = Some(file.probed_at);
        }
        Some(Resolution {
            chosen: None,
            tried,
            why,
            cached: true,
        })
    }
}

/// Probe URL: the catalogue model's path, the provider's own `decisions_path`, the table's path, then the data file's.
pub(crate) fn source_url(i: &Inputs<'_>, entry: &ProviderEntry, source: &DecisionSource, model: &str) -> String {
    let path = i
        .catalogue
        .provider(&entry.id)
        .and_then(|p| p.model(model))
        .and_then(|m| m.decisions_path.as_deref())
        .or_else(|| {
            i.settings
                .config
                .providers
                .get(&entry.id)
                .and_then(|s| s.decisions_path.as_deref())
        })
        .or(source.path.as_deref());
    let served = entry.model_or_default(model);
    resolve_url(entry.base_for(&served), path, i.data, &entry.id)
}

pub(crate) fn short(reason: &str, key: Option<&Secret>) -> String {
    let reason = key.map_or_else(|| reason.to_string(), |k| k.redact(reason));
    let line = reason.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(80).collect();
    if out.is_empty() {
        out = "no valid reply".into();
    }
    out
}

// [SOT:judge:source] A non-empty roles.judge wins with no probe, else the pin, else the first table source whose probe is valid.
pub async fn resolve(i: &Inputs<'_>) -> Resolution {
    if !i.settings.workflow.judge_models().is_empty() {
        return Resolution {
            chosen: None,
            tried: Vec::new(),
            why: Why::Explicit,
            cached: false,
        };
    }
    probe_sources(i).await
}

/// [`resolve`] without the `roles.judge` rule: the commands probe whatever the user picked.
pub async fn probe_sources(i: &Inputs<'_>) -> Resolution {
    let scoped = scope(i);
    if let Some(hit) = cached(i, &scoped) {
        return hit;
    }
    let why = if i.pin.is_some() { Why::Pinned } else { Why::Auto };
    let timeout = Duration::from_millis(i.settings.config.judge.timeout_ms);
    let client = DecisionsClient::new(timeout).ok();
    let mut tried: Vec<Tried> = Vec::new();
    let mut chosen: Option<(Chosen, String)> = None;
    let mut attempted = false;
    let held = read_book(i.cache_dir).choice.filter(|c| c.ok);
    let mut probes: Vec<Probe> = Vec::new();
    let mut failures: Vec<bool> = Vec::new();
    for s in &scoped {
        let mut record = Tried {
            provider: s.source.provider.clone(),
            model: s.source.model.clone(),
            outcome: Outcome::Skipped,
            at: None,
        };
        let (true, Some(entry)) = (chosen.is_none() && s.usable(), &s.entry) else {
            record.outcome = idle(s);
            tried.push(record);
            continue;
        };
        attempted = true;
        record.at = Some(i.now);
        let (candidates, checking): (Vec<String>, bool) = match &s.source.model {
            Some(model) => (vec![model.clone()], false),
            None => {
                let listed = judge_discover::listed(i.cache_dir, &entry.id);
                let mut ids: Vec<String> =
                    (i.pick)(Family::Jev, &listed).map(|picked| picked.id).into_iter().collect();
                // the model in use stays until a later one has passed
                if let Some(old) = held.as_ref().filter(|c| c.provider == entry.id)
                    && !ids.contains(&old.model)
                    && listed.iter().any(|e| e.id == old.model)
                {
                    ids.push(old.model.clone());
                }
                (ids, listed.is_empty())
            }
        };
        let mut reason = NO_MODEL.to_string();
        for model in candidates {
            let Some(client) = &client else {
                reason = "no http client".into();
                break;
            };
            let url = source_url(i, entry, &s.source, &model);
            let report = probe(client, entry, s.key.as_ref(), &model, &url).await;
            probes.push(Probe {
                provider: entry.id.clone(),
                id: model.clone(),
                ok: report.ok,
                reason: report.error.as_deref().map(|e| short(e, s.key.as_ref())),
                at: i.now,
                key_tag: s.tag(),
            });
            if report.ok {
                record.outcome = Outcome::Ok;
                record.model = Some(model.clone());
                chosen = Some((
                    Chosen {
                        provider: entry.id.clone(),
                        model,
                        path: s.source.path.clone(),
                    },
                    s.tag(),
                ));
                break;
            }
            reason = report.error.unwrap_or_default();
        }
        if record.outcome != Outcome::Ok {
            record.outcome = Outcome::Failed(short(&reason, s.key.as_ref()));
            failures.push(checking);
        }
        tried.push(record);
    }
    let pinned = i.pin.is_some();
    // [SOT:judge:first-list] A failure where every tried source is only Checking is not written.
    let failed_to_cache = attempted && !failures.iter().all(|c| *c);
    let choice = match &chosen {
        Some((choice, tag)) => Some(CacheFile {
            provider: choice.provider.clone(),
            model: choice.model.clone(),
            path: choice.path.clone(),
            ok: true,
            probed_at: i.now,
            key_tag: tag.clone(),
            pinned,
        }),
        None => failed_to_cache.then(|| CacheFile {
            provider: i.pin.clone().unwrap_or_default(),
            model: String::new(),
            path: None,
            ok: false,
            probed_at: i.now,
            key_tag: all_tag(&scoped),
            pinned,
        }),
    };
    if i.write_cache && choice.is_some() {
        let mut book = read_book(i.cache_dir);
        for probe in probes {
            book.keep(probe);
        }
        book.choice = choice;
        write_book(i.cache_dir, &book);
    }
    Resolution {
        chosen: chosen.map(|(c, _)| c),
        tried,
        why,
        cached: false,
    }
}

/// Builds the router over the keys and `chosen`, puts it on `ask` and on `state`; `false` when no lane exists.
pub fn activate(
    ask: &Arc<Asker>,
    settings: &Settings,
    chosen: Option<&Chosen>,
    deps: &Deps,
    sink: &Arc<DecisionSink>,
    state: Option<&SourceState>,
) -> bool {
    let router = build_router(settings, deps, chosen, Handle::current(), ask, sink).map(Arc::new);
    let built = router.is_some();
    match &router {
        Some(router) => ask.set_remote(router.clone()),
        None => ask.clear_remote(),
    }
    if let Some(state) = state {
        state.set_router(router);
    }
    built
}

fn pref_of(text: &str) -> SourcePref {
    match text.trim().to_ascii_lowercase().as_str() {
        "google" => SourcePref::Google,
        "jev" => SourcePref::Jev,
        _ => SourcePref::Auto,
    }
}

/// The latest model once no probe refused it; until a later one passes, the one in use.
fn google_model(deps: &Deps, key: &Secret) -> Option<String> {
    let listed = judge_discover::listed(&deps.cache_dir, "google");
    let latest = (deps.pick)(Family::GeminiDecision, &listed)?.id;
    let book = read_book(&deps.cache_dir);
    let tag = key_tag(&[key.expose()]);
    let probed = book.probe_of("google", &latest, &tag).filter(|p| p.fresh((deps.now)()));
    if probed.is_some_and(|p| p.ok) {
        return Some(latest);
    }
    let held = book
        .found
        .iter()
        .filter(|f| f.provider == "google" && f.state == judge_discover::State::Ok)
        .filter_map(|f| f.picked.as_ref())
        .find(|p| p.family == Family::GeminiDecision && listed.iter().any(|e| e.id == p.id))
        .map(|p| p.id.clone());
    held.or_else(|| probed.is_none().then_some(latest))
}

fn google_lane(settings: &Settings, registry: &Registry, deps: &Deps, concurrency: usize) -> Option<LaneInfo> {
    if pref_of(&settings.config.judge.source) == SourcePref::Jev {
        return None;
    }
    if judge_discover::named(settings).is_some_and(|id| id != "google") {
        return None;
    }
    let entry = registry.provider("google")?;
    let key = judge_discover::key_of(entry, &*deps.key, &*deps.row_key).0?;
    let key_tag = teff_provider::keys::tag(&key);
    let model = google_model(deps, &key)?;
    let transport = GeminiTransport::new(entry.clone(), Some(key), GeminiClient::new().ok()?, model);
    Some(LaneInfo {
        lane: Arc::new(Lane::new(Arc::new(transport), concurrency)),
        provider: "google".into(),
        key_tag,
    })
}

fn jev_lane(
    settings: &Settings,
    registry: &Registry,
    deps: &Deps,
    chosen: &Chosen,
    concurrency: usize,
) -> Option<LaneInfo> {
    let entry = registry.provider(&chosen.provider)?;
    let provider = settings.config.providers.get(&entry.id);
    let path = chosen
        .path
        .as_deref()
        .or_else(|| {
            deps.catalogue
                .provider(&entry.id)
                .and_then(|p| p.model(&chosen.model))
                .and_then(|m| m.decisions_path.as_deref())
        })
        .or_else(|| provider.and_then(|s| s.decisions_path.as_deref()));
    let served = entry.model_or_default(&chosen.model);
    let secret = judge_discover::key_of(entry, &*deps.key, &*deps.row_key).0;
    let key_tag = secret.as_ref().map(teff_provider::keys::tag).unwrap_or_default();
    let url = resolve_url(entry.base_for(&served), path, &deps.data, &entry.id);
    let rpm = provider.and_then(|s| s.rpm);
    let transport =
        JevTransport::new(entry.clone(), secret, url, chosen.model.clone(), served.price, rpm).ok()?;
    Some(LaneInfo {
        lane: Arc::new(Lane::new(Arc::new(transport), concurrency)),
        provider: chosen.provider.clone(),
        key_tag,
    })
}

// [SOT:judge:build-router] One router over a Google lane and a Jev lane, built from the keys.
pub fn build_router(
    settings: &Settings,
    deps: &Deps,
    chosen: Option<&Chosen>,
    handle: Handle,
    ask: &Arc<Asker>,
    sink: &Arc<DecisionSink>,
) -> Option<SourceRouter> {
    let judge = &settings.config.judge;
    let registry = Registry::from_catalogue(
        &deps.catalogue,
        &crate::providers::provider_settings(&settings.config),
    )
    .ok()?;
    let concurrency = judge.concurrency as usize;
    let pref = pref_of(&judge.source);
    let google = if pref == SourcePref::Jev {
        None
    } else {
        google_lane(settings, &registry, deps, concurrency)
    };
    let jev = if pref == SourcePref::Google {
        None
    } else {
        chosen.and_then(|c| jev_lane(settings, &registry, deps, c, concurrency))
    };
    let (first, second) = if pref == SourcePref::Jev { (jev, google) } else { (google, jev) };
    let lanes: Vec<LaneInfo> = first.into_iter().chain(second).collect();
    if lanes.is_empty() {
        return None;
    }
    let dispatch = DispatchCfg {
        single_timeout: Duration::from_millis(judge.timeout_ms),
        batch_timeout: Duration::from_millis(judge.batch_timeout_ms),
        cooldown: Duration::from_secs(judge.cooldown_s),
        count: ask.counter(),
        sleep: Arc::new(|wait: Duration| -> BoxFuture<'static, ()> { Box::pin(tokio::time::sleep(wait)) }),
    };
    let band_cfg = judge.clone();
    let cfg = RouterCfg {
        pref,
        dispatch,
        bands: Arc::new(move |source| band_for_source(&band_cfg, source).0),
        max_card_tokens: 800 + judge.context_tokens as usize,
        now: Arc::new(Instant::now),
    };
    let cache: Option<Arc<dyn AnswerCache>> = Some(Arc::new(DbAnswerCache::new(sink.db())));
    let notices = sink.clone();
    Some(SourceRouter::new(
        cfg,
        lanes,
        cache,
        sink.request_log(),
        Arc::new(move |text: &str| notices.notice(text)),
        handle,
    ))
}

/// Records `resolution` for the menu and, unless `roles.judge` is set, puts its choice on the session's asker.
pub fn use_resolution(
    cx: &crate::engine::CommandCx<'_>,
    settings: &Settings,
    resolution: &Resolution,
    deps: &Deps,
) {
    let state = cx.get::<SourceState>();
    if let Some(state) = &state {
        state.record(resolution);
    }
    let (Some(ask), Some(start)) = (cx.get::<Asker>(), cx.get::<PromptStart>()) else {
        return;
    };
    if !settings.workflow.judge_models().is_empty() {
        return;
    }
    let chosen = resolution.chosen.as_ref();
    if activate(&ask, settings, chosen, deps, &start.0.sink, state.as_deref())
        && let (Some(chosen), Some(state)) = (chosen, &state)
    {
        state.set_in_use(Some(chosen.clone()));
    }
}

/// `judge.mode` and the judge role of the files on disk now.
pub fn load_settings(home: &TeffHome, project: &ProjectRef, launch: &Path) -> Option<Settings> {
    let library = config::Library::open(home).ok()?;
    config::load_with_sources(home, project, &library, launch)
        .ok()
        .map(|(settings, _)| settings)
}

/// The settings allow a background resolution: no explicit judge list and the judge not off.
pub fn eligible(settings: &Settings) -> bool {
    settings.workflow.judge_models().is_empty() && settings.config.judge.mode != JudgeMode::Off
}

/// A source is configured: Google has a key, or a Jev source in `scoped` can be called.
fn configured(i: &Inputs<'_>, scoped: &[Scoped]) -> bool {
    scoped.iter().any(Scoped::usable) || google_key(i).is_some()
}

/// The Google key when the settings let Google be used.
fn google_key(i: &Inputs<'_>) -> Option<Secret> {
    if pref_of(&i.settings.config.judge.source) == SourcePref::Jev {
        return None;
    }
    if judge_discover::named(i.settings).is_some_and(|id| id != "google") {
        return None;
    }
    let registry =
        Registry::from_catalogue(i.catalogue, &crate::providers::provider_settings(&i.settings.config)).ok()?;
    judge_discover::key_of(registry.provider("google")?, i.key, i.row_key).0
}

/// The Google model has no good probe yet: it is probed before its lane is built.
fn google_unprobed(i: &Inputs<'_>) -> bool {
    let Some(key) = google_key(i) else {
        return false;
    };
    let listed = judge_discover::listed(i.cache_dir, "google");
    let Some(picked) = (i.pick)(Family::GeminiDecision, &listed) else {
        return false;
    };
    !read_book(i.cache_dir)
        .probe_of("google", &picked.id, &key_tag(&[key.expose()]))
        .is_some_and(|p| p.fresh(i.now))
}

/// The reason of a fresh failed Google probe of the picked model.
fn failed_probe_reason(deps: &Deps, settings: &Settings) -> Option<String> {
    let i = deps.inputs(settings, None, false);
    let key = google_key(&i)?;
    let listed = judge_discover::listed(i.cache_dir, "google");
    let picked = (i.pick)(Family::GeminiDecision, &listed)?;
    let book = read_book(i.cache_dir);
    let probe = book.probe_of("google", &picked.id, &key_tag(&[key.expose()]))?;
    if !probe.fresh(i.now) || probe.ok {
        return None;
    }
    probe.reason.clone().filter(|r| !r.is_empty())
}

/// What the session knows about the decision source; the command reads it.
#[derive(Default)]
pub struct SourceState {
    started: AtomicBool,
    finished: AtomicBool,
    waited: AtomicBool,
    done: Notify,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    in_use: Option<Chosen>,
    last: Option<Resolution>,
    router: Option<Arc<SourceRouter>>,
    discovery: Discovery,
}

impl SourceState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn in_use(&self) -> Option<Chosen> {
        self.lock().in_use.clone()
    }

    pub fn set_in_use(&self, chosen: Option<Chosen>) {
        self.lock().in_use = chosen;
    }

    pub fn last(&self) -> Option<Resolution> {
        self.lock().last.clone()
    }

    pub fn record(&self, resolution: &Resolution) {
        self.lock().last = Some(resolution.clone());
    }

    /// What was found per provider and family; the screens read it.
    pub fn discovery(&self) -> Discovery {
        self.lock().discovery.clone()
    }

    pub fn record_discovery(&self, discovery: Discovery) {
        self.lock().discovery = discovery;
    }

    pub fn set_router(&self, router: Option<Arc<SourceRouter>>) {
        self.lock().router = router;
    }

    pub fn router(&self) -> Option<Arc<SourceRouter>> {
        self.lock().router.clone()
    }

    /// Empty without a router.
    pub fn report(&self) -> Vec<LaneReport> {
        self.router().map(|r| r.report()).unwrap_or_default()
    }

    /// `None` without a router.
    pub fn serving(&self) -> Option<Source> {
        self.router().and_then(|r| r.serving())
    }

    /// True once a background resolution was started or finished from the cache.
    pub fn started(&self) -> bool {
        self.started.load(Ordering::SeqCst)
    }

    /// `true` for the one caller that gets to start the resolution.
    fn claim(&self) -> bool {
        !self.started.swap(true, Ordering::SeqCst)
    }

    fn mark_finished(&self) {
        self.finished.store(true, Ordering::SeqCst);
        self.done.notify_waiters();
    }

    /// Waits once per session, and only for a started resolution that has not finished.
    async fn wait_first(&self) {
        // made before the check, so a finish in between is not missed
        let wait = self.done.notified();
        if self.started()
            && !self.finished.load(Ordering::SeqCst)
            && !self.waited.swap(true, Ordering::SeqCst)
        {
            let _ = tokio::time::timeout(FIRST_WAIT, wait).await;
        }
    }
}

/// Held by the resolution task: a task lost before `finish` leaves no prompt waiting.
struct FinishGuard(Arc<SourceState>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

pub type DepsFn = Arc<dyn Fn() -> Deps + Send + Sync>;

/// Starts the resolution once and re-reads the settings at each prompt; shared by `install` and its hook.
struct Starter {
    home: TeffHome,
    project: ProjectRef,
    launch: PathBuf,
    ask: Arc<Asker>,
    sink: Arc<DecisionSink>,
    state: Arc<SourceState>,
    handle: Handle,
    deps: DepsFn,
}

impl Starter {
    /// With a good cached answer the judge is set here, with no wait; else one detached task resolves.
    fn start(self: &Arc<Self>, settings: Settings) {
        if !eligible(&settings) || self.state.started() {
            return;
        }
        let deps = (self.deps)();
        let pin = pin_from(&settings);
        let (found, hit, unprobed) = {
            let inputs = deps.inputs(&settings, pin.clone(), false);
            let scoped = scope(&inputs);
            (configured(&inputs, &scoped), cached(&inputs, &scoped), google_unprobed(&inputs))
        };
        // no key, no claim: a key added later starts the resolution at the next prompt
        if !found || !self.state.claim() {
            return;
        }
        let this = self.clone();
        if let Some(hit) = &hit
            && !unprobed
        {
            self.finish(&settings, &deps, hit.clone(), None);
            self.handle.spawn(async move { this.discover(&settings, &deps).await });
            return;
        }
        let guard = FinishGuard(self.state.clone());
        self.handle.spawn(async move {
            let _guard = guard;
            let list_error = this.fetch_lists(&settings, &deps, pin.clone()).await;
            let resolution = match hit {
                Some(hit) => hit,
                None => resolve(&deps.inputs(&settings, pin, false)).await,
            };
            this.finish(&settings, &deps, resolution, list_error);
            this.discover(&settings, &deps).await;
        });
    }

    /// Fetches the missing model list of each keyed source: the resolution picks its model from it.
    async fn fetch_lists(
        &self,
        settings: &Settings,
        deps: &Deps,
        pin: Option<String>,
    ) -> Option<String> {
        let wanted: Vec<(ProviderEntry, Option<Secret>)> = {
            let inputs = deps.inputs(settings, pin, false);
            let mut wanted: Vec<_> = scope(&inputs)
                .into_iter()
                .filter(|s| s.source.model.is_none() && s.usable())
                .filter_map(|s| Some((s.entry?, s.key)))
                .collect();
            let providers = crate::providers::provider_settings(&settings.config);
            if let Some(key) = google_key(&inputs)
                && let Ok(registry) = Registry::from_catalogue(&deps.catalogue, &providers)
                && let Some(entry) = registry.provider("google")
                && !wanted.iter().any(|(e, _)| e.id == entry.id)
            {
                wanted.push((entry.clone(), Some(key)));
            }
            wanted
        };
        let now = (deps.now)();
        let mut asked = Vec::new();
        let mut fetches = Vec::new();
        for (entry, key) in &wanted {
            if model_list::cached(&deps.cache_dir, &entry.id).is_none() {
                asked.push((entry.id == "google", key.as_ref()));
                fetches.push(model_list::refresh(&deps.cache_dir, entry, key.as_ref(), LIST_TIMEOUT, now));
            }
        }
        // a list that cannot be fetched stays missing, and the resolution says so
        let results = futures_util::future::join_all(fetches).await;
        asked.into_iter().zip(results).find_map(|((google, key), result)| match result {
            Err(error) if google => Some(short(&error.to_string(), key)),
            _ => None,
        })
    }

    /// The other providers of the list; Jev was probed by the resolution.
    async fn discover(&self, settings: &Settings, deps: &Deps) {
        // a named source is exclusive: the key of any other one is not read
        let pref = pref_of(&settings.config.judge.source);
        let named = |id: &str| match pref {
            SourcePref::Auto => true,
            SourcePref::Google => crate::judge_transport::source_of(id) == Source::Google,
            SourcePref::Jev => crate::judge_transport::source_of(id) == Source::Jev,
        };
        let key = |e: &ProviderEntry| if named(&e.id) { (deps.key)(e) } else { None };
        let row_key = |e: &ProviderEntry| if named(&e.id) { (deps.row_key)(e) } else { None };
        let mut inputs = deps.inputs(settings, None, false);
        inputs.key = &key;
        inputs.row_key = &row_key;
        let discovery = judge_discover::sweep(&inputs, Some(Family::Jev)).await;
        for line in &discovery.changes {
            self.sink.notice(line);
        }
        self.state.record_discovery(discovery);
    }

    fn finish(&self, settings: &Settings, deps: &Deps, resolution: Resolution, list_error: Option<String>) {
        self.state.record(&resolution);
        let chosen = resolution.chosen.as_ref();
        if !activate(&self.ask, settings, chosen, deps, &self.sink, Some(&self.state)) {
            // [SOT:judge:named-source-down] A named source that was tried and failed is named, in place of the warning.
            let named = match pref_of(&settings.config.judge.source) {
                SourcePref::Auto => None,
                SourcePref::Google => Some(Source::Google),
                SourcePref::Jev => Some(Source::Jev),
            };
            let failed = resolution.tried.iter().find_map(|t| match &t.outcome {
                Outcome::Failed(reason) => Some(reason.as_str()),
                _ => None,
            });
            let probe_reason = match named {
                Some(Source::Google) => failed_probe_reason(deps, settings),
                _ => None,
            };
            let reason = match named {
                // without a model nothing was asked, so nothing is known to be down
                Some(Source::Google) => list_error
                    .as_deref()
                    .or(failed.filter(|reason| *reason != NO_MODEL))
                    .or(probe_reason.as_deref()),
                _ => failed,
            };
            match named.zip(reason) {
                Some((source, reason)) => self.sink.notice(&unreachable_notice(source, reason)),
                None => self.sink.warning(NO_SOURCE_WARNING),
            }
        } else if let Some(chosen) = chosen {
            self.state.set_in_use(Some(chosen.clone()));
        }
        self.state.mark_finished();
    }
}

/// Re-reads the settings at each prompt, the way `JudgeRefresh` does, until the resolution has started.
pub struct PromptStart(Arc<Starter>);

impl PromptStart {
    pub fn refresh(&self) {
        let s = &self.0;
        if let Some(settings) = load_settings(&s.home, &s.project, &s.launch) {
            s.start(settings);
        }
    }
}

impl Hook for PromptStart {
    fn name(&self) -> &str {
        "judge source"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::UserPrompt
    }
    fn run<'a>(&'a self, _: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if !self.0.state.started() {
                self.refresh();
            }
            // [SOT:judge:first-start-wait] A prompt waits, 20 s at most, for a started first resolution.
            self.0.state.wait_first().await;
            if let Some(router) = self.0.state.router() {
                router.new_turn();
            }
            HookReply::default()
        })
    }
}

pub fn install(
    b: &mut EngineBuilder,
    p: &Prepared,
    ask: &Arc<Asker>,
    sink: &Arc<DecisionSink>,
) {
    let home = p.home.clone();
    install_with(b, p, ask, sink, Arc::new(move || Deps::real(&home)));
}

/// [`install`] with the catalogue, keys and clock supplied by the caller (tests). It makes no network call and returns at once.
pub fn install_with(
    b: &mut EngineBuilder,
    p: &Prepared,
    ask: &Arc<Asker>,
    sink: &Arc<DecisionSink>,
    deps: DepsFn,
) {
    let state = Arc::new(SourceState::default());
    b.put(state.clone());
    let Ok(handle) = Handle::try_current() else {
        return;
    };
    let starter = Arc::new(Starter {
        home: p.home.clone(),
        project: p.project.clone(),
        launch: p.launch.clone(),
        ask: ask.clone(),
        sink: sink.clone(),
        state,
        handle,
        deps,
    });
    starter.start(p.settings.clone());
    let prompt = Arc::new(PromptStart(starter));
    b.hook(prompt.clone());
    b.put(prompt);
}
