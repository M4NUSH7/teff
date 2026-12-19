//! `/providers-decisions`: choose which provider serves typed decisions and set its key in place.

use std::path::PathBuf;
use std::sync::Arc;

use teff_core::commands::{
    Command, CommandSpec, Registry, applied, complain, menu_key, menu_key_prompt, menu_row,
    open_menu, say,
};
use teff_core::config::{Settings, Target, TeffHome};
use teff_core::engine::{CommandCx, EngineBuilder};
use teff_core::gate::view::judge::{LaneState, source_rows};
use teff_core::judge_source::{
    self, Chosen, Deps, DepsFn, Outcome, Resolution, SourceState, unix_now,
};
use teff_core::protocol::{Menu, MenuAct, MenuPrompt, RowMark};
use teff_provider::keys::{self, KeySource, KeyVault, Secret};
use teff_provider::{ProviderEntry, Registry as ProviderRegistry};

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Vault = Arc<dyn KeyVault + Send + Sync>;

const MENU: &str = "decisions-source";
const USAGE: &str = "/providers-decisions [auto | vercel | openrouter | typesafe | opencode-go | opencode]";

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

pub struct DecisionSource {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    vault: Vault,
    env: EnvFn,
    deps: DepsFn,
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
}

/// `OpenRouter`, `Vercel AI Gateway`, `TypeSafe`: the names of the table's sources.
fn label(id: &str, entry: Option<&ProviderEntry>) -> String {
    match id {
        "openrouter" => "OpenRouter".into(),
        "vercel" => "Vercel AI Gateway".into(),
        "typesafe" => "TypeSafe".into(),
        _ => entry.map_or_else(|| id.to_string(), |e| e.name.clone()),
    }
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
    /// Probes `id` alone. The cache is written only when the settings pin that source.
    async fn probe_one(&self, settings: &Settings, id: &str, write_cache: bool) -> Probed {
        let deps = (self.deps)();
        let mut inputs = deps.inputs(settings, Some(id.to_string()), true);
        inputs.write_cache = write_cache;
        Probed {
            resolution: judge_source::probe_sources(&inputs).await,
        }
    }

    /// Resolves under the settings now on disk, ignoring the cache, and uses the result.
    async fn refresh(&self, cx: &mut CommandCx<'_>) -> Option<Resolution> {
        let settings = self.settings().ok()?;
        let deps = (self.deps)();
        let pin = judge_source::pin_from(&settings);
        let resolution = judge_source::probe_sources(&deps.inputs(&settings, pin, true)).await;
        judge_source::use_resolution(cx, &settings, &resolution, &deps);
        Some(resolution)
    }

    /// Resolves under the settings now on disk and uses the result, taking `id`'s result from `known`
    /// (a probe a moment ago) instead of probing that source again.
    async fn refresh_reusing(&self, cx: &mut CommandCx<'_>, settings: &Settings, id: &str, known: &Resolution) {
        let deps = (self.deps)();
        let pin = judge_source::pin_from(settings);
        let resolution = if pin.is_some() {
            // Pinned to another source: only that one is probed, so `id` is not probed twice.
            judge_source::probe_sources(&deps.inputs(settings, pin, true)).await
        } else {
            let (mut tried, mut chosen) = (Vec::new(), None);
            for source in &judge_source::jev_sources() {
                let one = match (&chosen, source.provider == id) {
                    (Some(_), _) => None,
                    (None, true) => Some(known.clone()),
                    (None, false) => Some(self.probe_one(settings, &source.provider, false).await.resolution),
                };
                let found = one.and_then(|r| {
                    chosen = chosen.take().or(r.chosen);
                    r.tried.into_iter().next()
                });
                tried.push(found.unwrap_or_else(|| judge_source::Tried {
                    provider: source.provider.clone(),
                    model: source.model.clone(),
                    outcome: Outcome::Skipped,
                    at: None,
                }));
            }
            Resolution { chosen, tried, why: judge_source::Why::Auto, cached: false }
        };
        judge_source::use_resolution(cx, settings, &resolution, &deps);
    }

    /// Probes `id`, tells the user, and keeps the settings' own resolution current.
    async fn probe_and_report(&self, cx: &mut CommandCx<'_>, id: &str, keep_key: bool) {
        let Ok(settings) = self.settings() else {
            return complain(cx, "the configuration could not be read");
        };
        let deps = (self.deps)();
        let pinned_here = judge_source::pin_from(&settings).as_deref() == Some(id);
        let probed = self.probe_one(&settings, id, pinned_here).await;
        match probed.chosen() {
            Some(chosen) => say(
                cx,
                &format!("probe ok: decisions from {}", chosen.label()),
            ),
            None if keep_key => say(
                cx,
                &format!("probe failed: {}; the key is kept", probed.reason()),
            ),
            None => say(cx, &format!("probe failed: {}", probed.reason())),
        }
        if pinned_here {
            judge_source::use_resolution(cx, &settings, &probed.resolution, &deps);
        } else {
            self.refresh_reusing(cx, &settings, id, &probed.resolution).await;
        }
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
        let deps = (self.deps)();
        let registry = ProviderRegistry::from_catalogue(
            &deps.catalogue,
            &teff_core::providers::provider_settings(&settings.config),
        );
        let Some(entry) = registry.ok().and_then(|r| r.provider(id).cloned()) else {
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
        self.probe_and_report(cx, id, true).await;
    }

    /// `enter` and `/providers-decisions <id>`: probe first, save only on success.
    async fn use_source(&self, cx: &mut CommandCx<'_>, id: &str) {
        let Ok(settings) = self.settings() else {
            return complain(cx, "the configuration could not be read");
        };
        let probed = self.probe_one(&settings, id, true).await;
        let Some(chosen) = probed.chosen().cloned() else {
            return say(cx, &format!("Not saved: {}", probed.reason()));
        };
        if let Err(e) = self.write("judge.provider", id) {
            return complain(cx, &format!("Not saved: {e}"));
        }
        applied(cx);
        say(
            cx,
            &format!(
                "Decisions now come from {} (saved to user config)",
                chosen.label()
            ),
        );
        if !settings.workflow.judge_models().is_empty() {
            say(cx, "note: workflow.roles.judge is set and wins over this source");
        }
        judge_source::use_resolution(cx, &settings, &probed.resolution, &(self.deps)());
    }

    /// `a` and `/providers-decisions auto`.
    async fn use_auto(&self, cx: &mut CommandCx<'_>) {
        if let Err(e) = self.write("judge.provider", "auto") {
            return complain(cx, &format!("Not saved: {e}"));
        }
        applied(cx);
        say(cx, "Decisions source is the automatic order (saved to user config)");
        match self.refresh(cx).await.and_then(|r| r.chosen) {
            Some(chosen) => say(cx, &format!("probe ok: decisions from {}", chosen.label())),
            None => say(cx, "no source works yet: press k on a source to set its key"),
        }
    }

    /// The menu: one row per table source; reads settings, keys and the cache, makes no request.
    fn open(&self, cx: &mut CommandCx<'_>, selected: Option<String>) {
        let settings = match self.settings() {
            Ok(s) => s,
            Err(e) => return complain(cx, &e),
        };
        let deps = (self.deps)();
        let registry = ProviderRegistry::from_catalogue(
            &deps.catalogue,
            &teff_core::providers::provider_settings(&settings.config),
        )
        .ok();
        let state = cx.get::<SourceState>();
        let in_use = state.as_ref().and_then(|s| s.in_use());
        let last = state.as_ref().and_then(|s| s.last());
        let cache = judge_source::read_cache(&deps.cache_dir);
        let now = unix_now();
        let explicit = !settings.workflow.judge_models().is_empty();
        let rows = judge_source::jev_sources()
            .iter()
            .map(|source| {
                let id = &source.provider;
                let entry = registry.as_ref().and_then(|r| r.provider(id));
                let found = entry.and_then(|e| lookup(e, &self.vault, &self.env));
                let key_cell = match &found {
                    Some((secret, from)) => {
                        format!("{} {}", describe_source(from), keys::mask(secret.expose()))
                    }
                    None => "none".into(),
                };
                let usable = found.is_some() || entry.is_some_and(|e| e.local);
                let tried = last
                    .as_ref()
                    .and_then(|r| r.tried.iter().find(|t| t.provider == *id));
                let state_cell = if !usable {
                    "no key".to_string()
                } else if !explicit && in_use.as_ref().is_some_and(|c| c.provider == *id) {
                    "in use".into()
                } else {
                    match (tried.map(|t| (&t.outcome, t.at)), &cache, &found) {
                        (Some((Outcome::Ok, Some(at))), ..) => format!("probe ok {}", age(now, at)),
                        (Some((Outcome::Failed(reason), _)), ..) => format!("probe failed: {reason}"),
                        (_, Some(file), Some((secret, _)))
                            if file.ok
                                && file.provider == *id
                                && file.key_tag == judge_source::key_tag(&[secret.expose()]) =>
                        {
                            format!("probe ok {}", age(now, file.probed_at))
                        }
                        _ => "not probed".into(),
                    }
                };
                let mut row = menu_row(id, vec![label(id, entry), key_cell, state_cell]);
                if !explicit && in_use.as_ref().is_some_and(|c| c.provider == *id) {
                    row.mark = RowMark::On;
                }
                row
            })
            .collect();
        let footer = if explicit {
            "in use: set in roles.judge".to_string()
        } else if let Some(chosen) = &in_use {
            format!("in use: {}", chosen.label())
        } else {
            "no source in use yet; k sets a key, p probes".to_string()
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
                title: "Typed-decision source".into(),
                columns: ["source", "key", "state"].into_iter().map(String::from).collect(),
                rows,
                keys: vec![
                    menu_key_prompt(
                        "k",
                        "set key",
                        MenuPrompt {
                            label: "API key for {cell:0} (hidden)".into(),
                            initial: String::new(),
                            secret: true,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key("p", "probe now"),
                    menu_key("enter", "use this source"),
                    menu_key("a", "automatic order"),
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
                ("a", _) => {
                    self.use_auto(cx).await;
                    self.open(cx, None);
                }
                ("k", Some(id)) => {
                    let typed = act.input.clone().unwrap_or_default();
                    self.set_key(cx, &id, &typed).await;
                    self.open(cx, Some(id));
                }
                ("p", Some(id)) => {
                    self.probe_and_report(cx, &id, false).await;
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

    fn rows_of(event: &Event) -> Vec<(String, Vec<String>)> {
        match event {
            Event::Menu { rows, .. } => rows
                .iter()
                .map(|r| (r.key.clone(), r.cells.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn footer_of(event: &Event) -> String {
        match event {
            Event::Menu { footer, .. } => footer.clone().unwrap_or_default(),
            _ => String::new(),
        }
    }

    const TS_ENV: &[(&str, &str)] = &[("TYPESAFE_API_KEY", "ts-from-environment-0123456789")];

    #[tokio::test(flavor = "multi_thread")]
    async fn p_probes_the_source_once_and_the_refresh_reuses_that_result() {
        let mut s = Session::new(TS_ENV, 200).await;
        s.command("").await;
        let out = s.menu("typesafe", "p", None).await;
        assert!(lines(&out).contains(&"probe ok: decisions from typesafe/jev-latest".to_string()), "{:?}", lines(&out));
        assert_eq!(s.requests().len(), 1, "one probe request: {:?}", s.requests());
        assert_eq!(s.in_use().as_deref(), Some("typesafe/jev-latest"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_menu_has_a_row_per_source_with_key_and_state_and_the_footer() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", LONG_KEY)], 200).await;
        let opened = s.command("").await;
        let menu = menu_of(&opened);
        let Event::Menu { columns, keys, .. } = menu else {
            unreachable!()
        };
        assert_eq!(columns, &["source", "key", "state"]);
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["k", "p", "enter", "a", "esc"]);
        assert!(keys[0].prompt.as_ref().unwrap().secret, "the key is typed hidden");
        let rows = rows_of(menu);
        let ids: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(ids, ["vercel", "openrouter", "typesafe", "opencode-go", "opencode"]);
        assert_eq!(rows[0].1, ["Vercel AI Gateway", "none", "no key"]);
        assert_eq!(
            rows[1].1,
            [
                "OpenRouter".to_string(),
                format!("env OPENROUTER_API_KEY {}", keys::mask(LONG_KEY)),
                "not probed".to_string()
            ]
        );
        assert_eq!(rows[2].1, ["TypeSafe", "none", "no key"]);
        let footer = footer_of(menu);
        assert_eq!(footer, "no source in use yet; k sets a key, p probes");
        assert!(
            !format!("{opened:?}").contains(LONG_KEY),
            "the key never reaches the front end"
        );
        assert!(s.requests().is_empty(), "opening the menu probes nothing");

        let probed = s.menu("openrouter", "p", None).await;
        assert!(
            lines(&probed).contains(&"probe ok: decisions from openrouter/typesafe/jev-1.14".to_string()),
            "{:?}",
            lines(&probed)
        );
        assert_eq!(rows_of(menu_of(&probed))[1].1[2], "in use");
        assert_eq!(s.in_use().as_deref(), Some("openrouter/typesafe/jev-1.14"));
        let again = s.command("").await;
        assert_eq!(
            footer_of(menu_of(&again)),
            "in use: openrouter/typesafe/jev-1.14"
        );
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
        let rows = rows_of(menu_of(&out));
        assert_eq!(rows[2].1[1], format!("keychain {}", keys::mask(TYPED)));
        assert_eq!(rows[2].1[2], "in use");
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
    async fn enter_on_a_good_source_saves_it_and_a_writes_auto() {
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
        let auto = s.menu("typesafe", "a", None).await;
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
            ["usage: /providers-decisions [auto | vercel | openrouter | typesafe | opencode-go | opencode]"]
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
