//! `teff provider add|check|list|rm`, the setup step that offers `add`, and the doctor check
//! per configured provider.
//!
//! Keys live in the environment or the OS keychain; when the keychain refuses, the key goes to a file with mode 0600 and the command says so.
//! That file is the credentials file that `OsVault` writes.

use std::future::Future;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use clap::{Subcommand, ValueEnum};
use teff_core::config::{self, Target, TeffHome};
use teff_provider::catalogue;
use teff_provider::keys::{self, KeySource, KeyStore, KeyVault, OsVault, Secret, Stored};
use teff_provider::probe::{self, CapabilityFile, LastCheck, ProbeOptions, format_name};
use teff_provider::{ProviderEntry, Registry, WireFormat};

use crate::cmd::doctor::{CheckResult, DoctorCheck, DoctorContext};
use crate::cmd::setup::{SetupContext, SetupStep};

/// A check older than this is reported by `doctor` as stale.
const STALE_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);

/// Providers offered first by `teff setup`.
const SETUP_FIRST: [&str; 20] = [
    "openrouter",
    "vercel",
    "typesafe",
    "opencode",
    "opencode-go",
    "tokenrouter",
    "deepseek",
    "fireworks-ai",
    "huggingface",
    "zai",
    "moonshotai",
    "lmstudio",
    "anthropic",
    "openai",
    "google",
    "xai",
    "groq",
    "togetherai",
    "mistral",
    "cerebras",
];

#[derive(Subcommand, Debug, PartialEq)]
pub enum ProviderCommand {
    /// Add a provider: take its key from the environment or the keychain, then check it
    Add {
        /// Catalogue id (`openrouter`, `opencode-go`, ...) or a new id for a custom endpoint
        id: String,
        /// Base URL of a provider the catalogue does not list
        #[arg(long)]
        base_url: Option<String>,
        /// Wire format of a provider the catalogue does not list
        #[arg(long, value_enum)]
        format: Option<FormatArg>,
    },
    /// List the models, probe each wire format with one tool request, store the capabilities
    Check {
        /// One provider; every configured provider when left out
        id: Option<String>,
        /// Probe this model instead of the cheapest one of each wire format
        #[arg(long)]
        model: Option<String>,
        /// Fetch the model catalogue from models.dev first
        #[arg(long)]
        refresh_catalogue: bool,
    },
    /// Configured providers, where each key comes from, and the last check
    List,
    /// The decision-provider list: state, family, model found and key source
    Decisions,
    /// Remove a provider's config section and keychain entry
    Rm {
        id: String,
        /// Do not ask first
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum FormatArg {
    ChatCompletions,
    Responses,
    Messages,
    Gemini,
    Decisions,
}

impl FormatArg {
    fn wire(self) -> WireFormat {
        match self {
            FormatArg::ChatCompletions => WireFormat::ChatCompletions,
            FormatArg::Responses => WireFormat::Responses,
            FormatArg::Messages => WireFormat::Messages,
            FormatArg::Gemini => WireFormat::Gemini,
            FormatArg::Decisions => WireFormat::Decisions,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "chat_completions" | "chat" | "completions" => Some(FormatArg::ChatCompletions),
            "responses" => Some(FormatArg::Responses),
            "messages" | "anthropic" => Some(FormatArg::Messages),
            "gemini" | "google" => Some(FormatArg::Gemini),
            "decisions" => Some(FormatArg::Decisions),
            _ => None,
        }
    }
}

// ---- seams: terminal, keychain, environment ----

/// Questions put to the person at the keyboard.
pub trait Ui {
    fn interactive(&self) -> bool;
    /// `None` at end of input.
    fn line(&self, prompt: &str) -> Option<String>;
    /// Reads with echo off.
    fn secret(&self, prompt: &str) -> Option<String>;

    /// One line of output. The terminal prints it; the TUI shows it in the transcript.
    fn say(&self, text: &str) {
        println!("{text}");
    }

    /// A warning. The terminal prints it to stderr.
    fn warn(&self, text: &str) {
        eprintln!("{text}");
    }

    fn confirm(&self, prompt: &str) -> bool {
        self.line(&format!("{prompt} [y/N] "))
            .is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

pub struct Terminal;

impl Ui for Terminal {
    fn interactive(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn line(&self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        }
    }

    fn secret(&self, prompt: &str) -> Option<String> {
        rpassword::prompt_password(prompt).ok()
    }
}

/// Reads, writes and removes keys.
pub trait Keychain {
    fn get(&self, provider: &str) -> Option<String>;
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String>;
    /// `false` when there was no entry.
    fn delete(&self, provider: &str) -> Result<bool, String>;

    /// Whether the stored key of `provider` lives in the credentials file.
    fn file_stored(&self, _provider: &str) -> bool {
        false
    }

    /// The key names of `provider` in insertion order.
    fn names(&self, provider: &str) -> Vec<String> {
        self.get(provider).map(|_| keys::DEFAULT_KEY.to_string()).into_iter().collect()
    }

    /// The name of the active key of `provider`.
    fn active(&self, _provider: &str) -> String {
        keys::DEFAULT_KEY.to_string()
    }

    fn set_active(&self, _provider: &str, name: &str) -> Result<(), String> {
        if name == keys::DEFAULT_KEY { Ok(()) } else { Err(NO_NAMES.to_string()) }
    }

    fn get_named(&self, provider: &str, name: &str) -> Option<String> {
        if name == keys::DEFAULT_KEY { self.get(provider) } else { None }
    }

    fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
        if name == keys::DEFAULT_KEY { self.set(provider, key) } else { Err(NO_NAMES.to_string()) }
    }

    /// `false` when there was no such key.
    fn delete_named(&self, provider: &str, name: &str) -> Result<bool, String> {
        if name == keys::DEFAULT_KEY { self.delete(provider) } else { Err(NO_NAMES.to_string()) }
    }
}

/// What a keychain without named keys answers for any other name.
const NO_NAMES: &str = "named keys are not supported by this keychain";

pub struct OsKeychain;

impl Keychain for OsKeychain {
    fn get(&self, provider: &str) -> Option<String> {
        OsVault::default_location().get(provider)
    }

    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        OsVault::default_location().set(provider, key)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        OsVault::default_location().delete(provider)
    }

    fn file_stored(&self, provider: &str) -> bool {
        OsVault::default_location().stored_ids().iter().any(|id| id == provider)
    }

    fn names(&self, provider: &str) -> Vec<String> {
        OsVault::default_location().names(provider)
    }

    fn active(&self, provider: &str) -> String {
        OsVault::default_location().active(provider)
    }

    fn set_active(&self, provider: &str, name: &str) -> Result<(), String> {
        OsVault::default_location().set_active(provider, name)
    }

    fn get_named(&self, provider: &str, name: &str) -> Option<String> {
        OsVault::default_location().get_named(provider, name)
    }

    fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
        OsVault::default_location().set_named(provider, name, key)
    }

    fn delete_named(&self, provider: &str, name: &str) -> Result<bool, String> {
        OsVault::default_location().delete_named(provider, name)
    }
}

pub(crate) struct AsStore<'a>(pub(crate) &'a dyn Keychain);

impl KeyStore for AsStore<'_> {
    fn get(&self, provider: &str) -> Option<String> {
        self.0.get(provider)
    }
}

pub struct Deps<'a> {
    pub ui: &'a dyn Ui,
    pub keychain: &'a dyn Keychain,
    pub env: &'a dyn Fn(&str) -> Option<String>,
}

pub struct Ctx {
    pub home: TeffHome,
    pub launch: PathBuf,
}

impl Ctx {
    fn cache(&self) -> PathBuf {
        self.home.cache()
    }

    fn capabilities_path(&self) -> PathBuf {
        self.cache().join(probe::CAPABILITIES_FILE)
    }
}

/// True when the catalogue lists `id`: its address and wire format are fixed.
pub fn is_default(home: &TeffHome, id: &str) -> bool {
    probe::effective_catalogue(&home.cache()).is_default(id)
}

/// The sentence for an edit of a default provider's address or key source.
fn default_only_key(id: &str) -> String {
    format!("{id} is a default provider; only its key can be changed; next: change the key with teff provider add {id}")
}

// ---- entry point ----

pub fn run(cmd: ProviderCommand) -> ExitCode {
    let ctx = match TeffHome::resolve() {
        Ok(home) => Ctx {
            home,
            launch: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        },
        Err(e) => {
            eprintln!("teff provider: {e}");
            return ExitCode::FAILURE;
        }
    };
    let env = |name: &str| std::env::var(name).ok();
    let deps = Deps {
        ui: &Terminal,
        keychain: &OsKeychain,
        env: &env,
    };
    match block_on(execute(&ctx, &deps, cmd)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("teff provider: {e}");
            ExitCode::FAILURE
        }
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime builds")
        .block_on(future)
}

/// `Ok(false)` when a check failed.
pub async fn execute(ctx: &Ctx, deps: &Deps<'_>, cmd: ProviderCommand) -> Result<bool, String> {
    match cmd {
        ProviderCommand::Add {
            id,
            base_url,
            format,
        } => {
            prepare(ctx, deps, &id, base_url.as_deref(), format)?;
            check(ctx, deps, Some(&id), ProbeOptions::default(), false).await
        }
        ProviderCommand::Check {
            id,
            model,
            refresh_catalogue,
        } => {
            let opts = ProbeOptions {
                model,
                ..Default::default()
            };
            check(ctx, deps, id.as_deref(), opts, refresh_catalogue).await
        }
        ProviderCommand::List => {
            for line in list_lines(&statuses(ctx, deps)?, SystemTime::now()) {
                deps.ui.say(&line);
            }
            Ok(true)
        }
        ProviderCommand::Decisions => {
            for line in decision_lines(ctx, deps)? {
                deps.ui.say(&line);
            }
            Ok(true)
        }
        ProviderCommand::Rm { id, yes } => remove(ctx, deps, &id, yes).map(|()| true),
    }
}

// ---- shared state ----

fn load_config(ctx: &Ctx) -> Result<config::Config, String> {
    let project = teff_store::project::discover(&ctx.launch).map_err(|e| e.to_string())?;
    let library = teff_store::Library::open(&ctx.home).map_err(|e| e.to_string())?;
    config::load(&ctx.home, &project, &library)
        .map(|settings| settings.config)
        .map_err(|e| e.to_string())
}

fn registry(ctx: &Ctx, cfg: &config::Config) -> Result<Registry, String> {
    Registry::load(&ctx.cache(), &teff_core::providers::provider_settings(cfg))
        .map_err(|e| e.to_string())
}

fn find_key(entry: &ProviderEntry, deps: &Deps<'_>) -> Option<(Secret, KeySource)> {
    keys::lookup_with(&entry.id, &entry.key_env, deps.env, &AsStore(deps.keychain))
}

/// `text` with every copy of the key replaced by its mask: a provider that echoes the key in
/// an error body never gets it printed.
fn redact(text: &str, key: Option<&Secret>) -> String {
    match key.map(Secret::expose) {
        Some(k) if !k.is_empty() => text.replace(k, &keys::mask(k)),
        _ => text.to_string(),
    }
}

fn describe_source(source: &KeySource) -> String {
    match source {
        KeySource::Env(var) => format!("env {var}"),
        KeySource::Keychain => "keychain".to_string(),
    }
}

fn set_global(ctx: &Ctx, key: &str, value: &str) -> Result<(), String> {
    let project = teff_store::project::discover(&ctx.launch).map_err(|e| e.to_string())?;
    config::set(&ctx.home, &project, key, value, Target::Global)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Ids become TOML table names and keychain accounts.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

// ---- add ----

/// Everything `add` does before the check: the config section and the key.
fn prepare(
    ctx: &Ctx,
    deps: &Deps<'_>,
    id: &str,
    base_url: Option<&str>,
    format: Option<FormatArg>,
) -> Result<(), String> {
    add_section(ctx, deps, id, base_url, format)?;
    let cfg = load_config(ctx)?;
    let registry = registry(ctx, &cfg)?;
    let entry = registry
        .provider(id)
        .ok_or_else(|| format!("provider `{id}` is not configured; next: add it with teff provider add {id}"))?;
    obtain_key(deps, entry)
}

/// `add` up to the key: validates `id` and writes its config section (the custom endpoint
/// from the flags, else questions). The CLI and the TUI add flow share it.
pub fn add_section(
    ctx: &Ctx,
    deps: &Deps<'_>,
    id: &str,
    base_url: Option<&str>,
    format: Option<FormatArg>,
) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!(
            "`{id}` is not a usable provider id (letters, digits, `-` and `_`); next: choose an id of letters, digits, - and _"
        ));
    }
    let cfg = load_config(ctx)?;
    let known = probe::effective_catalogue(&ctx.cache())
        .provider(id)
        .cloned();
    if known.is_some() && (base_url.is_some() || format.is_some()) {
        return Err(format!(
            "{id} is a default provider; its address cannot be changed; next: add your own endpoint under another id with teff provider add <id> --base-url <url> --format <format>"
        ));
    }
    let configured = cfg.providers.get(id);
    match &known {
        Some(p) => {
            if configured.is_none_or(|c| c.key_env.is_none()) {
                // The section is what makes the provider "added"; the variable is what
                // `check` and the sessions look the key up by.
                match p.key_env.first() {
                    Some(var) => set_global(ctx, &format!("providers.{id}.key_env"), var)?,
                    None => set_global(ctx, &format!("providers.{id}.base_url"), &p.base_url)?,
                }
            }
        }
        None => {
            let complete = configured.is_some_and(|c| c.base_url.is_some() && c.format.is_some());
            if !complete {
                let (url, format) = custom_endpoint(deps, id, base_url, format)?;
                set_global(ctx, &format!("providers.{id}.base_url"), &url)?;
                set_global(
                    ctx,
                    &format!("providers.{id}.format"),
                    format_name(format.wire()),
                )?;
            }
            if configured.is_none_or(|c| c.key_env.is_none()) {
                set_global(
                    ctx,
                    &format!("providers.{id}.key_env"),
                    &default_key_var(id),
                )?;
            }
        }
    }
    Ok(())
}

// [SOT:providers:add] The add flow of `/providers`: env detection, the key sentence, the check sentence.

/// The environment variable that already holds `id`'s key, when one is set and not empty.
pub fn env_key_var(
    ctx: &Ctx,
    env: &dyn Fn(&str) -> Option<String>,
    id: &str,
) -> Option<String> {
    let mut vars: Vec<String> = load_config(ctx)
        .ok()
        .and_then(|cfg| cfg.providers.get(id).and_then(|p| p.key_env.clone()))
        .into_iter()
        .collect();
    if let Some(known) = probe::effective_catalogue(&ctx.cache()).provider(id) {
        vars.extend(known.key_env.iter().cloned());
    } else {
        vars.push(default_key_var(id));
    }
    vars.into_iter()
        .find(|var| env(var).is_some_and(|value| !value.trim().is_empty()))
}

/// The last four characters of a key; a short key shows none, so the tail never gives it away.
pub fn key_tail(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 12 {
        return "…".into();
    }
    chars[chars.len() - 4..].iter().collect()
}

/// The key step of the TUI add flow, after [`add_section`]: stores a pasted key, else uses
/// the one already found. Returns the sentence to show and whether a key was stored. The key
/// itself is never in the sentence.
pub fn add_key(
    ctx: &Ctx,
    deps: &Deps<'_>,
    id: &str,
    pasted: Option<&str>,
) -> Result<(String, bool), String> {
    let cfg = load_config(ctx)?;
    let registry = registry(ctx, &cfg)?;
    let entry = registry
        .provider(id)
        .ok_or_else(|| format!("provider `{id}` is not configured; next: add it with teff provider add {id}"))?;
    if let Some(key) = pasted.map(str::trim).filter(|k| !k.is_empty()) {
        let hint = entry
            .key_env
            .first()
            .map_or_else(String::new, |var| format!(" or set {var}"));
        let stored = deps
            .keychain
            .set_named(&entry.id, keys::DEFAULT_KEY, &Secret::new(key.to_string()))
            .map_err(|e| format!("{e}; store the key in an environment variable instead{hint}"))?;
        let sentence = teff_core::commands::confirm::key_saved(id, &key_tail(key), &stored.describe());
        return Ok((sentence, true));
    }
    match find_key(entry, deps) {
        Some((_, KeySource::Env(var))) => Ok((
            format!("Using {var} from your environment; nothing was stored"),
            false,
        )),
        Some((_, KeySource::Keychain)) => Ok(("Using the key already in the keychain".to_string(), false)),
        None if entry.local => Ok((format!("{} runs on this machine; no key needed", entry.id), false)),
        None => Err(format!(
            "no key entered; next: run teff provider add {} again and enter the key, or set {} in your environment",
            entry.id,
            entry.key_env.first().cloned().unwrap_or_else(|| default_key_var(&entry.id))
        )),
    }
}

fn default_key_var(id: &str) -> String {
    format!("{}_API_KEY", id.to_ascii_uppercase().replace('-', "_"))
}

/// Base URL and wire format of a provider the catalogue does not list: flags, else questions.
fn custom_endpoint(
    deps: &Deps<'_>,
    id: &str,
    base_url: Option<&str>,
    format: Option<FormatArg>,
) -> Result<(String, FormatArg), String> {
    let missing = |what: &str| {
        format!("`{id}` is not in the catalogue; pass --base-url and --format ({what} is missing); next: pass --base-url and --format, or choose a catalogue id")
    };
    let url = match base_url {
        Some(url) => url.to_string(),
        None if deps.ui.interactive() => deps
            .ui
            .line(&format!(
                "Base URL of `{id}` (for example https://host/v1): "
            ))
            .unwrap_or_default(),
        None => return Err(missing("--base-url")),
    };
    let url = url.trim().trim_end_matches('/').to_string();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!(
            "base URL `{url}` must start with http:// or https://; next: give a full address such as https://host/v1"
        ));
    }
    let format = match format {
        Some(f) => f,
        None if deps.ui.interactive() => {
            let answer = deps
                .ui
                .line("Wire format (chat_completions, responses, messages, gemini, decisions) [chat_completions]: ")
                .unwrap_or_default();
            if answer.trim().is_empty() {
                FormatArg::ChatCompletions
            } else {
                FormatArg::parse(&answer)
                    .ok_or_else(|| {
                        format!(
                            "unknown wire format `{}`; next: use one of chat_completions, responses, messages, gemini, decisions",
                            answer.trim()
                        )
                    })?
            }
        }
        None => return Err(missing("--format")),
    };
    Ok((url, format))
}

/// Uses the environment variable when it is set, else the keychain entry, else asks for the
/// key with echo off and stores it in the keychain.
fn obtain_key(deps: &Deps<'_>, entry: &ProviderEntry) -> Result<(), String> {
    match find_key(entry, deps) {
        Some((_, KeySource::Env(var))) => {
            deps.ui.say(&format!("using the key from the environment variable {var}"));
            return Ok(());
        }
        Some((_, KeySource::Keychain)) => {
            deps.ui.say("using the key already in the keychain");
            return Ok(());
        }
        None => {}
    }
    if entry.local {
        deps.ui.say(&format!("{} runs on this machine; no key needed", entry.id));
        return Ok(());
    }
    let hint = entry
        .key_env
        .first()
        .map_or_else(String::new, |var| format!(" or set {var}"));
    if !deps.ui.interactive() {
        return Err(format!(
            "no key for `{}`: run `teff provider add {}` in a terminal{hint}",
            entry.id, entry.id
        ));
    }
    let key = deps
        .ui
        .secret(&format!("API key for {} (input hidden): ", entry.name))
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .ok_or("no key entered")?;
    let stored = deps
        .keychain
        .set(&entry.id, &Secret::new(key))
        .map_err(|e| format!("{e}; store the key in an environment variable instead{hint}"))?;
    deps.ui.say(&stored.describe());
    Ok(())
}

// ---- check ----

/// What a check found for one provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub id: String,
    /// The models the key reaches, when the list was fetched.
    pub models: Option<usize>,
    /// Why it failed, in one line and without the key.
    pub failure: Option<String>,
}

/// The one sentence the TUI says after a check; `saved` tells whether a key was stored.
pub fn check_text(c: &Checked, saved: bool) -> String {
    match (&c.failure, c.models) {
        (None, Some(1)) => format!("Checked {}: 1 model", c.id),
        (None, Some(n)) => format!("Checked {}: {n} models", c.id),
        (None, None) => format!("Checked {}", c.id),
        (Some(why), _) => format!(
            "Check failed for {}: {why} ({})",
            c.id,
            if saved { "the key is saved" } else { "the provider is added" }
        ),
    }
}

/// Probes one provider, as `check` does (capabilities stored too), and reports what it found.
pub async fn checked(ctx: &Ctx, deps: &Deps<'_>, id: &str) -> Checked {
    let mut seen = Vec::new();
    let result = check_report(ctx, deps, Some(id), ProbeOptions::default(), false, &mut seen).await;
    match (seen.pop(), result) {
        (Some(found), _) => found,
        (None, Err(e)) => Checked { id: id.to_string(), models: None, failure: Some(e) },
        (None, Ok(_)) => Checked { id: id.to_string(), models: None, failure: Some("no result".into()) },
    }
}

/// Probes `id`, or every configured provider. `Ok(false)` when any probe failed.
pub async fn check(
    ctx: &Ctx,
    deps: &Deps<'_>,
    id: Option<&str>,
    opts: ProbeOptions,
    refresh: bool,
) -> Result<bool, String> {
    check_report(ctx, deps, id, opts, refresh, &mut Vec::new()).await
}

async fn check_report(
    ctx: &Ctx,
    deps: &Deps<'_>,
    id: Option<&str>,
    opts: ProbeOptions,
    refresh: bool,
    seen: &mut Vec<Checked>,
) -> Result<bool, String> {
    let mut all_ok = true;
    if refresh {
        match refresh_catalogue_now(&ctx.home, deps.env).await {
            Ok(summary) => deps.ui.say(&format!("ok    catalogue  refreshed  {summary}")),
            Err(e) => {
                all_ok = false;
                deps.ui.say(&format!("fail  catalogue  refresh  {e}"));
            }
        }
    }
    let project = teff_store::project::discover(&ctx.launch).map_err(|e| e.to_string())?;
    let library = teff_store::Library::open(&ctx.home).map_err(|e| e.to_string())?;
    let settings = config::load(&ctx.home, &project, &library).map_err(|e| e.to_string())?;
    let cfg = settings.config.clone();
    let catalogue = probe::effective_catalogue(&ctx.cache());
    let registry = registry(ctx, &cfg)?;
    let ids: Vec<String> = match id {
        Some(id) if registry.provider(id).is_some() => vec![id.to_string()],
        Some(id) => {
            return Err(format!(
                "unknown provider `{id}`; add it with `teff provider add {id}`"
            ));
        }
        None => cfg.providers.keys().cloned().collect(),
    };
    if ids.is_empty() {
        deps.ui.say("no providers configured; run `teff provider add <id>`");
        return Ok(all_ok);
    }

    let mut capabilities = CapabilityFile::load(&ctx.capabilities_path());
    let mut spent = teff_provider::Usage::default();
    let mut probed = false;
    for id in &ids {
        let Some(entry) = registry.provider(id) else {
            continue;
        };
        let key = find_key(entry, deps);
        if key.is_none() && !entry.local {
            all_ok = false;
            let var = entry.key_env.first().map_or("a key", String::as_str);
            deps.ui.say(&format!(
                "fail  {id}  -  no key (set {var} or run `teff provider add {id}`)"
            ));
            seen.push(Checked { id: id.clone(), models: None, failure: Some("no key".into()) });
            continue;
        }
        let judge_models: Vec<String> = settings.workflow.judge_models().iter().filter(|m| m.provider == *id).map(|m| m.model.clone()).collect();
        let report = probe::check_provider_with_decisions(
            entry,
            key.as_ref().map(|(secret, _)| secret),
            &opts,
            SystemTime::now(),
            &probe::DecisionsProbe { catalogue: &catalogue, settings: cfg.providers.get(id), models: &judge_models },
        )
        .await;
        for line in report.lines() {
            deps.ui.say(&redact(&line, key.as_ref().map(|(secret, _)| secret)));
        }
        for outcome in &report.decisions { deps.ui.say(&outcome.line()); }
        let secret = key.as_ref().map(|(secret, _)| secret);
        let failure = match &report.listed {
            Err(e) => Some(e.clone()),
            Ok(_) => report.formats.iter().find(|f| !f.ok).map(|f| f.detail.clone()),
        };
        seen.push(Checked {
            id: id.clone(),
            models: report.listed.as_ref().ok().copied(),
            failure: failure.map(|why| redact(why.lines().next().unwrap_or(""), secret)),
        });
        probe::add_usage(&mut spent, &report.tokens());
        probed = true;
        all_ok &= report.ok();
        report.apply(&mut capabilities);
        let unused: Vec<_> = teff_provider::decisions::capable_models(entry, &catalogue, &capabilities, cfg.providers.get(id))
            .into_iter().filter(|m| !judge_models.contains(m)).map(|m| format!("{id}/{m}")).collect();
        if !unused.is_empty() { deps.ui.say(&format!("judge models outside role: {}", unused.join(", "))); }
    }
    if probed {
        if let Err(e) = capabilities.save(&ctx.capabilities_path()) {
            deps.ui.warn(&format!(
                "warning: could not write {}: {e}",
                ctx.capabilities_path().display()
            ));
        }
        deps.ui.say(&format!(
            "tokens spent: input {}, output {}, cache read {}, cache write {}",
            spent.input, spent.output, spent.cache_read, spent.cache_write
        ));
        if let Some(cost) = spent.cost_usd { deps.ui.say(&format!("cost spent: ${cost:.6}")); }
    }
    Ok(all_ok)
}

/// Fetches the catalogue (models.dev, or `TEFF_CATALOGUE_URL`) into `cache/catalogue.json`.
pub async fn refresh_catalogue_now(
    home: &TeffHome,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, String> {
    let url = env("TEFF_CATALOGUE_URL").unwrap_or_else(|| catalogue::SOURCE_URL.to_string());
    let client = teff_provider::http::client().map_err(|e| e.to_string())?;
    let report = probe::refresh_catalogue(&client, &url, &home.cache()).await?;
    Ok(format!(
        "{} providers, {} models",
        report.kept_providers, report.kept_models
    ))
}

/// The refresh `teff update` performs. A failure is a warning: the cached or embedded
/// catalogue keeps working. A custom release base (a mirror, or a test server) means no
/// models.dev, so the refresh then runs only when `TEFF_CATALOGUE_URL` names a source.
pub async fn refresh_for_update() {
    let env = |name: &str| std::env::var(name).ok();
    if env(crate::release::TEFF_RELEASE_BASE_ENV).is_some() && env("TEFF_CATALOGUE_URL").is_none() {
        return;
    }
    let home = match TeffHome::resolve() {
        Ok(home) => home,
        Err(e) => {
            eprintln!("warning: model catalogue not refreshed: {e}");
            return;
        }
    };
    match refresh_catalogue_now(&home, &env).await {
        Ok(summary) => println!("refreshed the model catalogue ({summary})"),
        Err(e) => eprintln!("warning: model catalogue not refreshed: {e}"),
    }
}

// ---- list ----

struct Status {
    id: String,
    local: bool,
    key_vars: Vec<String>,
    key: Option<KeySource>,
    /// The key was found in the credentials file rather than the OS keychain.
    from_file: bool,
    /// `<name> <tag>` of the key (`keys::tag`); never the key.
    masked: Option<String>,
    base_url: String,
    last: Option<LastCheck>,
}

// [SOT:cli:provider-sources] The provider list and doctor share this session lookup and key source word.
fn statuses(ctx: &Ctx, deps: &Deps<'_>) -> Result<Vec<Status>, String> {
    let cfg = load_config(ctx)?;
    let registry = registry(ctx, &cfg)?;
    let capabilities = CapabilityFile::load(&ctx.capabilities_path());
    let mut statuses = Vec::new();
    for entry in registry.providers() {
        let configured = cfg.providers.contains_key(&entry.id);
        let found = find_key(entry, deps);
        if found.is_none() && !configured {
            continue;
        }
        let from_file = matches!(found.as_ref().map(|(_, source)| source), Some(KeySource::Keychain))
            && deps.keychain.file_stored(&entry.id);
        statuses.push(Status {
            id: entry.id.clone(),
            local: entry.local,
            key_vars: entry.key_env.clone(),
            masked: found.as_ref().map(|(secret, source)| name_and_tag(deps, &entry.id, secret, source)),
            key: found.map(|(_, source)| source),
            from_file,
            base_url: entry.base_url.clone(),
            last: capabilities.last_check(&entry.id),
        });
    }
    Ok(statuses)
}

/// `<name> <tag>` of a stored key, the tag alone of an environment key: the only forms of a key a screen may show.
fn name_and_tag(deps: &Deps<'_>, id: &str, key: &Secret, source: &KeySource) -> String {
    match source {
        KeySource::Env(_) => keys::tag(key),
        KeySource::Keychain => format!("{} {}", deps.keychain.active(id), keys::tag(key)),
    }
}

fn age(secs: u64) -> String {
    match secs {
        0..60 => "just now".to_string(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

fn last_text(last: Option<LastCheck>, now: SystemTime) -> String {
    match last {
        None => "never checked".to_string(),
        Some(check) => format!(
            "{}, {}",
            if check.ok { "ok" } else { "failed" },
            age(probe::unix_secs(now).saturating_sub(check.at))
        ),
    }
}

/// Where the key comes from, never the key.
fn source_text(s: &Status) -> String {
    match (&s.key, s.local) {
        (Some(KeySource::Keychain), _) if s.from_file => "file".to_string(),
        (Some(source), _) => describe_source(source),
        (None, true) => "none needed".to_string(),
        (None, false) => "missing".to_string(),
    }
}

fn state_text(s: &Status) -> &'static str {
    if s.key.is_some() {
        "key found"
    } else {
        "no key"
    }
}

/// The key's source and, at most, its mask.
fn list_lines(statuses: &[Status], now: SystemTime) -> Vec<String> {
    if statuses.is_empty() {
        return vec!["no providers configured; run `teff provider add <id>`".to_string()];
    }
    let mut lines = vec![format!(
        "{:<16}  {:<9}  {:<40}  {}",
        "provider", "state", "key", "last check"
    )];
    for s in statuses {
        let key = match &s.masked {
            Some(masked) => format!("{}  {masked}", source_text(s)),
            None => source_text(s),
        };
        lines.push(format!(
            "{:<16}  {:<9}  {:<40}  {}",
            s.id,
            state_text(s),
            key,
            last_text(s.last, now)
        ));
    }
    lines
}

fn decision_lines(ctx: &Ctx, deps: &Deps<'_>) -> Result<Vec<String>, String> {
    let cfg = load_config(ctx)?;
    let registry = registry(ctx, &cfg)?;
    let list = teff_provider::decisions::DecisionProviders::default();
    let cache = ctx.cache();
    let mut lines = Vec::new();
    for provider in &list.providers {
        let entry = registry.provider(&provider.id);
        let row = teff_core::judge_discover::row_key_id(&provider.id);
        let own = keys::lookup_with(&row, &[], deps.env, &AsStore(deps.keychain));
        let (key_from, source) = match own {
            Some((_, source)) => ("own".to_string(), decision_source(&row, &source, deps)),
            None => match entry.and_then(|e| find_key(e, deps)) {
                Some((_, source)) => (
                    "/providers".to_string(),
                    decision_source(&provider.id, &source, deps),
                ),
                None => ("none".to_string(), "no key".to_string()),
            },
        };
        let state = if source == "no key" { "no key" } else { "key found" };
        let entries = teff_provider::model_list::cached_entries(&cache, &provider.id);
        let models: Vec<String> = if entries.is_empty() {
            vec!["no model list".to_string()]
        } else {
            provider
                .paths
                .keys()
                .filter_map(|family| {
                    teff_provider::decision_family::pick(*family, &entries)
                        .map(|picked| format!("{} {}", family.as_str(), picked.id))
                })
                .collect()
        };
        let models = if models.is_empty() {
            "no decision model".to_string()
        } else {
            models.join(", ")
        };
        lines.push(format!(
            "{:<22}  {:<9}  {:<30}  key from {} ({source})",
            provider.id, state, models, key_from
        ));
    }
    Ok(lines)
}

fn decision_source(id: &str, source: &KeySource, deps: &Deps<'_>) -> String {
    match source {
        KeySource::Env(var) => format!("env {var}"),
        KeySource::Keychain if deps.keychain.file_stored(id) => "file".to_string(),
        KeySource::Keychain => "keychain".to_string(),
    }
}

// ---- the `/provider` menu's reads and edits ----

/// One configured provider as the `/provider` menu shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: String,
    /// `env VAR`, `keychain`, `none needed` or `missing`.
    pub source: String,
    /// `<name> <tag>` of the key, `-` without one.
    pub masked: String,
    pub base_url: String,
    pub last: String,
    /// The variable the key is looked up by, when one is named.
    pub key_env: Option<String>,
    /// The catalogue lists it: only its key can be changed.
    pub default: bool,
}

pub fn provider_rows(ctx: &Ctx, deps: &Deps<'_>) -> Result<Vec<ProviderRow>, String> {
    let now = SystemTime::now();
    let catalogue = probe::effective_catalogue(&ctx.cache());
    Ok(statuses(ctx, deps)?
        .into_iter()
        .map(|s| ProviderRow {
            default: catalogue.is_default(&s.id),
            source: source_text(&s),
            masked: s.masked.clone().unwrap_or_else(|| "-".into()),
            last: last_text(s.last, now),
            key_env: s.key_vars.first().cloned(),
            id: s.id,
            base_url: s.base_url,
        })
        .collect())
}

/// One row of the `/providers` list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogRow {
    pub id: String,
    /// An environment key, a stored key, or a local provider.
    pub connected: bool,
    /// `connected`, `local` or `not connected`.
    pub state: String,
    /// `<name> <tag>`, `env <VARIABLE>` or `-`; never a key.
    pub key: String,
    pub last: String,
}

/// Every catalogue provider and every configured custom one: the connected ones first, each group in catalogue order.
pub fn dialog_rows(ctx: &Ctx, deps: &Deps<'_>) -> Result<Vec<DialogRow>, String> {
    let cfg = load_config(ctx)?;
    let catalogue = probe::effective_catalogue(&ctx.cache());
    let capabilities = CapabilityFile::load(&ctx.capabilities_path());
    let now = SystemTime::now();
    // Id, the variables its key is read from, whether it runs on this machine.
    let mut all: Vec<(String, Vec<String>, bool)> = Vec::new();
    for p in &catalogue.providers {
        let mut vars: Vec<String> = cfg.providers.get(&p.id).and_then(|c| c.key_env.clone()).into_iter().collect();
        vars.extend(p.key_env.iter().cloned());
        all.push((p.id.clone(), vars, p.local));
    }
    for (id, c) in &cfg.providers {
        if catalogue.provider(id).is_none() {
            let var = c.key_env.clone().unwrap_or_else(|| default_key_var(id));
            all.push((id.clone(), vec![var], c.base_url.as_deref().is_some_and(catalogue::is_local)));
        }
    }
    let rows: Vec<DialogRow> = all
        .into_iter()
        .map(|(id, vars, local)| {
            let env_var = vars.iter().find(|v| (deps.env)(v).is_some_and(|value| !value.trim().is_empty()));
            let stored = deps.keychain.get(&id).map(Secret::new);
            let (key, connected) = match (env_var, stored) {
                (Some(var), _) => (format!("env {var}"), true),
                (None, Some(secret)) => (format!("{} {}", deps.keychain.active(&id), keys::tag(&secret)), true),
                (None, None) => ("-".to_string(), local),
            };
            let state = match (connected, key.as_str()) {
                (false, _) => "not connected",
                (true, "-") => "local",
                (true, _) => "connected",
            };
            DialogRow { last: last_text(capabilities.last_check(&id), now), id, connected, state: state.into(), key }
        })
        .collect();
    let (up, down): (Vec<DialogRow>, Vec<DialogRow>) = rows.into_iter().partition(|r| r.connected);
    Ok(up.into_iter().chain(down).collect())
}

fn configured(ctx: &Ctx, id: &str) -> Result<(), String> {
    if load_config(ctx)?.providers.contains_key(id) {
        Ok(())
    } else {
        Err(format!("provider `{id}` is not configured; next: add it with teff provider add {id}"))
    }
}

/// Names the environment variable `id`'s key is read from; config refuses what is not a name.
pub fn set_key_env(ctx: &Ctx, id: &str, var: &str) -> Result<String, String> {
    configured(ctx, id)?;
    if is_default(&ctx.home, id) {
        return Err(default_only_key(id));
    }
    set_global(ctx, &format!("providers.{id}.key_env"), var.trim())?;
    Ok(format!("{id} reads its key from the environment variable {}", var.trim()))
}

/// Sets `id`'s base URL.
pub fn set_base_url(ctx: &Ctx, id: &str, url: &str) -> Result<String, String> {
    configured(ctx, id)?;
    if is_default(&ctx.home, id) {
        return Err(default_only_key(id));
    }
    let url = url.trim().trim_end_matches('/');
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("base URL `{url}` must start with http:// or https://; next: give a full address such as https://host/v1"));
    }
    set_global(ctx, &format!("providers.{id}.base_url"), url)?;
    Ok(format!("{id} base URL {url}"))
}

// ---- rm ----

fn remove(ctx: &Ctx, deps: &Deps<'_>, id: &str, yes: bool) -> Result<(), String> {
    let cfg = load_config(ctx)?;
    if !cfg.providers.contains_key(id) {
        return Err(format!("provider `{id}` is not configured; next: add it with teff provider add {id}"));
    }
    let registry = registry(ctx, &cfg)?;
    let source = registry
        .provider(id)
        .and_then(|e| find_key(e, deps))
        .map(|(_, s)| s);
    if !yes {
        if !deps.ui.interactive() {
            return Err("not a terminal; pass --yes to remove without asking".into());
        }
        if !deps.ui.confirm(&format!(
            "Remove provider `{id}` (its config section and keychain entry)?"
        )) {
            deps.ui.say(&format!("kept {id}"));
            return Ok(());
        }
    }
    if deps.keychain.delete(id)? {
        deps.ui.say(&format!("removed the keychain entry of {id}"));
    }
    let path = ctx.home.config_toml();
    match std::fs::read_to_string(&path) {
        Ok(text) => match remove_section(&text, id)? {
            Some(text) => {
                std::fs::write(&path, text)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?;
                deps.ui.say(&format!(
                    "removed [providers.{id}] from {}",
                    path.display()
                ));
            }
            None => deps.ui.say(&format!(
                "[providers.{id}] is not in {}; it comes from a project file",
                path.display()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    }
    let mut capabilities = CapabilityFile::load(&ctx.capabilities_path());
    capabilities.remove_provider(id);
    // Best effort: the capability file is a cache.
    let _ = capabilities.save(&ctx.capabilities_path());
    if let Some(KeySource::Env(var)) = source {
        deps.ui.say(&format!("the environment variable {var} is not touched"));
    }
    Ok(())
}

/// `config` without `[providers.<id>]` and its sub-tables, comments elsewhere kept. `None`
/// when the file has no such section. An error when the result would not be the same file
/// minus that provider (dotted keys written some other way): edit it by hand then.
pub(crate) fn remove_section(config: &str, id: &str) -> Result<Option<String>, String> {
    let mut kept = String::with_capacity(config.len());
    // Comment lines seen inside the removed section; they belong to the next table if it stays.
    let mut pending: Vec<&str> = Vec::new();
    let mut skipping = false;
    let mut removed = false;
    for line in config.split_inclusive('\n') {
        if let Some(path) = table_path(line) {
            let inside = path.len() >= 2 && path[0] == "providers" && path[1] == id;
            if inside {
                removed = true;
                if !skipping {
                    drop_trailing_comments(&mut kept);
                }
            } else {
                pending.iter().for_each(|comment| kept.push_str(comment));
                kept.push_str(line);
            }
            pending.clear();
            skipping = inside;
        } else if !skipping {
            kept.push_str(line);
        } else if line.trim_start().starts_with('#') {
            pending.push(line);
        } else {
            pending.clear();
        }
    }
    let table: toml::Table =
        toml::from_str(&kept).map_err(|e| format!("could not edit config.toml: {e}"))?;
    if table.get("providers").and_then(|p| p.get(id)).is_some() {
        return Err(format!(
            "could not remove `providers.{id}` from config.toml automatically; delete it by hand"
        ));
    }
    Ok(removed.then_some(kept))
}

/// Cuts the comment lines that touch the end of `text`: a table's own comments. A blank line
/// ends them.
fn drop_trailing_comments(text: &mut String) {
    loop {
        let body = text.strip_suffix('\n').unwrap_or(text);
        let start = body.rfind('\n').map_or(0, |i| i + 1);
        if !body[start..].trim().starts_with('#') {
            return;
        }
        text.truncate(start);
    }
}

/// The dotted name of a `[table]` or `[[array]]` header line.
fn table_path(line: &str) -> Option<Vec<String>> {
    let text = line.trim_start();
    let inner = match text.strip_prefix("[[") {
        Some(rest) => rest.split_once("]]")?.0,
        None => text.strip_prefix('[')?.split_once(']')?.0,
    };
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in inner.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => parts.push(std::mem::take(&mut current).trim().to_string()),
            (None, c) => current.push(c),
        }
    }
    parts.push(current.trim().to_string());
    Some(parts)
}

// ---- setup step ----

/// Offers the catalogue's providers and runs `add` for the one picked. Skipped without a
/// terminal or when a provider is already configured; `teff doctor` reports a skip.
pub struct StepProvider;

impl SetupStep for StepProvider {
    fn name(&self) -> &'static str {
        "provider"
    }

    fn run(&self, ctx: &SetupContext) -> crate::cmd::setup::Result<()> {
        let env = |name: &str| std::env::var(name).ok();
        let deps = Deps {
            ui: &Terminal,
            keychain: &OsKeychain,
            env: &env,
        };
        let ctx = Ctx {
            home: ctx.home.clone(),
            launch: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        };
        if let Err(e) = block_on(offer(&ctx, &deps)) {
            eprintln!("provider setup skipped: {e}; run `teff provider add <id>` later");
        }
        Ok(())
    }
}

async fn offer(ctx: &Ctx, deps: &Deps<'_>) -> Result<(), String> {
    if !load_config(ctx)?.providers.is_empty() {
        return Ok(());
    }
    if !deps.ui.interactive() {
        deps.ui.say("no provider configured; run `teff provider add <id>` to add one");
        return Ok(());
    }
    let catalogue = probe::effective_catalogue(&ctx.cache());
    let mut choices: Vec<&str> = SETUP_FIRST
        .iter()
        .copied()
        .filter(|id| catalogue.provider(id).is_some())
        .collect();
    deps.ui.say("Add a provider (a key is needed; skip with an empty answer):");
    for (i, id) in choices.iter().enumerate() {
        let name = catalogue.provider(id).map_or(*id, |p| p.name.as_str());
        deps.ui.say(&format!("  {:>2}. {id}  ({name})", i + 1));
    }
    deps.ui.say("  or type any other catalogue id, or a new id for your own endpoint");
    let answer = deps.ui.line("Provider: ").unwrap_or_default();
    let answer = answer.trim();
    if answer.is_empty() {
        deps.ui.say("skipped; run `teff provider add <id>` when you have a key");
        return Ok(());
    }
    let id = match answer.parse::<usize>() {
        Ok(n) if (1..=choices.len()).contains(&n) => choices.swap_remove(n - 1).to_string(),
        Ok(_) => return Err(format!("`{answer}` is not in the list")),
        Err(_) => answer.to_string(),
    };
    prepare(ctx, deps, &id, None, None)?;
    check(ctx, deps, Some(&id), ProbeOptions::default(), false).await?;
    Ok(())
}

// ---- doctor check ----

pub struct ProviderCheck;

impl DoctorCheck for ProviderCheck {
    fn name(&self) -> &'static str {
        "provider"
    }

    fn check(&self, ctx: &DoctorContext) -> Vec<CheckResult> {
        let env = |name: &str| std::env::var(name).ok();
        let deps = Deps {
            ui: &Terminal,
            keychain: &OsKeychain,
            env: &env,
        };
        let ctx = Ctx {
            home: ctx.home.clone(),
            launch: ctx.launch.clone(),
        };
        match statuses(&ctx, &deps) {
            Ok(statuses) => doctor_results(self.name(), &statuses, SystemTime::now()),
            Err(e) => vec![CheckResult::warn(
                self.name(),
                format!("could not read the providers: {e}"),
            )],
        }
    }
}

fn doctor_results(name: &str, statuses: &[Status], now: SystemTime) -> Vec<CheckResult> {
    if statuses.is_empty() {
        return vec![CheckResult::warn(
            name,
            "no providers configured; run `teff provider add <id>`",
        )];
    }
    let lines = list_lines(statuses, now);
    statuses
        .iter()
        .zip(lines.into_iter().skip(1))
        .map(|(s, line)| {
            let id = &s.id;
            if s.key.is_none() {
                if s.local {
                    return CheckResult::ok(name, format!("{line} (local, no key needed)"));
                }
                let var = s.key_vars.first().map_or("a key", String::as_str);
                return CheckResult::fail(
                    name,
                    format!("{line}; no key (set {var} or run `teff provider add {id}`)"),
                );
            }
            let secs = |check: LastCheck| probe::unix_secs(now).saturating_sub(check.at);
            match s.last {
                None => CheckResult::warn(name, format!("{line} (run `teff provider check {id}`)")),
                Some(check) if Duration::from_secs(secs(check)) > STALE_AFTER => {
                    CheckResult::warn(name, format!("{line} (older than 7 days)"))
                }
                Some(check) if !check.ok => {
                    CheckResult::warn(name, format!("{line} (run `teff provider check {id}`)"))
                }
                Some(check) => CheckResult::ok(name, format!("{line} (checked {})", age(secs(check)))),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};
    use std::io::Read;
    use std::net::TcpListener;

    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: ProviderCommand,
    }

    fn parse(args: &[&str]) -> Result<ProviderCommand, clap::Error> {
        let mut argv = vec!["provider"];
        argv.extend(args);
        Cli::try_parse_from(argv).map(|cli| cli.command)
    }

    #[test]
    fn parses_the_four_subcommands() {
        assert_eq!(
            parse(&["add", "openrouter"]).unwrap(),
            ProviderCommand::Add {
                id: "openrouter".into(),
                base_url: None,
                format: None
            }
        );
        assert_eq!(
            parse(&[
                "add",
                "mine",
                "--base-url",
                "http://127.0.0.1:8080/v1",
                "--format",
                "responses"
            ])
            .unwrap(),
            ProviderCommand::Add {
                id: "mine".into(),
                base_url: Some("http://127.0.0.1:8080/v1".into()),
                format: Some(FormatArg::Responses)
            }
        );
        assert_eq!(
            parse(&["check"]).unwrap(),
            ProviderCommand::Check {
                id: None,
                model: None,
                refresh_catalogue: false
            }
        );
        assert_eq!(
            parse(&["check", "deepseek", "--model", "m", "--refresh-catalogue"]).unwrap(),
            ProviderCommand::Check {
                id: Some("deepseek".into()),
                model: Some("m".into()),
                refresh_catalogue: true
            }
        );
        assert_eq!(parse(&["list"]).unwrap(), ProviderCommand::List);
        assert_eq!(
            parse(&["rm", "x", "--yes"]).unwrap(),
            ProviderCommand::Rm {
                id: "x".into(),
                yes: true
            }
        );
    }

    #[test]
    fn rejects_what_is_not_a_command() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["remove", "x"]).is_err());
        assert!(parse(&["add"]).is_err(), "add needs an id");
        assert!(parse(&["rm"]).is_err(), "rm needs an id");
        assert!(parse(&["add", "x", "--format", "grpc"]).is_err());
        assert!(parse(&["list", "extra"]).is_err());
    }

    #[test]
    fn format_answers_and_ids() {
        assert_eq!(
            FormatArg::parse("Chat-Completions"),
            Some(FormatArg::ChatCompletions)
        );
        assert_eq!(FormatArg::parse(" messages "), Some(FormatArg::Messages));
        assert_eq!(FormatArg::parse("soap"), None);
        assert!(valid_id("opencode-go") && valid_id("my_gw2"));
        assert!(!valid_id("") && !valid_id("a.b") && !valid_id("-x") && !valid_id("a b"));
        assert_eq!(default_key_var("opencode-go"), "OPENCODE_GO_API_KEY");
    }

    // ---- fakes ----

    #[derive(Default)]
    struct FakeKeychain(RefCell<BTreeMap<String, String>>);

    impl Keychain for FakeKeychain {
        fn get(&self, provider: &str) -> Option<String> {
            self.0.borrow().get(provider).cloned()
        }

        fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
            self.0
                .borrow_mut()
                .insert(provider.into(), key.expose().into());
            Ok(Stored::Keychain)
        }

        fn delete(&self, provider: &str) -> Result<bool, String> {
            Ok(self.0.borrow_mut().remove(provider).is_some())
        }
    }

    struct Scripted {
        interactive: bool,
        lines: RefCell<VecDeque<String>>,
        secrets: RefCell<VecDeque<String>>,
        /// Everything said or warned, in order.
        out: RefCell<Vec<String>>,
    }

    impl Scripted {
        fn new(interactive: bool, lines: &[&str], secrets: &[&str]) -> Self {
            Scripted {
                interactive,
                lines: RefCell::new(lines.iter().map(|s| s.to_string()).collect()),
                secrets: RefCell::new(secrets.iter().map(|s| s.to_string()).collect()),
                out: RefCell::new(Vec::new()),
            }
        }
    }

    impl Ui for Scripted {
        fn interactive(&self) -> bool {
            self.interactive
        }

        fn line(&self, _prompt: &str) -> Option<String> {
            self.lines.borrow_mut().pop_front()
        }

        fn secret(&self, _prompt: &str) -> Option<String> {
            self.secrets.borrow_mut().pop_front()
        }

        fn say(&self, text: &str) {
            self.out.borrow_mut().push(text.to_string());
        }

        fn warn(&self, text: &str) {
            self.out.borrow_mut().push(text.to_string());
        }
    }

    fn ctx(dir: &tempfile::TempDir) -> Ctx {
        let home = TeffHome::at(dir.path().join("home"));
        home.ensure().unwrap();
        let launch = dir.path().join("work");
        std::fs::create_dir_all(&launch).unwrap();
        Ctx { home, launch }
    }

    fn config_text(ctx: &Ctx) -> String {
        std::fs::read_to_string(ctx.home.config_toml()).unwrap_or_default()
    }

    const KEY: &str = "sk-live-0123456789abcdef";

    #[test]
    fn add_uses_the_environment_key_and_stores_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "OPENROUTER_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &env,
        };
        prepare(&ctx, &deps, "openrouter", None, None).unwrap();

        assert!(
            keychain.0.borrow().is_empty(),
            "an environment key is not copied anywhere"
        );
        let text = config_text(&ctx);
        assert!(
            text.contains("[providers.openrouter]")
                && text.contains("key_env = \"OPENROUTER_API_KEY\""),
            "{text}"
        );
        assert!(!text.contains(KEY));
        // Adding again changes nothing.
        prepare(&ctx, &deps, "openrouter", None, None).unwrap();
        assert_eq!(config_text(&ctx), text);
    }

    #[test]
    fn add_without_an_environment_key_stores_the_typed_key_in_the_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(true, &[], &[&format!("  {KEY}  ")]);
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &|_| None,
        };
        prepare(&ctx, &deps, "deepseek", None, None).unwrap();
        assert_eq!(
            keychain.0.borrow().get("deepseek").map(String::as_str),
            Some(KEY)
        );
        assert!(!config_text(&ctx).contains(KEY));

        // Without a terminal and without a key, add refuses instead of hanging.
        let mute = Scripted::new(false, &[], &[]);
        let deps = Deps {
            ui: &mute,
            keychain: &FakeKeychain::default(),
            env: &|_| None,
        };
        let err = prepare(&ctx, &deps, "moonshotai", None, None).unwrap_err();
        assert!(
            err.contains("no key for `moonshotai`") && err.contains("MOONSHOT_API_KEY"),
            "{err}"
        );
    }

    #[test]
    fn custom_providers_get_a_config_section() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "MY_GW_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &env,
        };
        let err = prepare(&ctx, &deps, "my-gw", None, None).unwrap_err();
        assert!(err.contains("--base-url"), "{err}");
        assert!(
            prepare(
                &ctx,
                &deps,
                "my-gw",
                Some("ftp://x"),
                Some(FormatArg::Messages)
            )
            .is_err()
        );

        prepare(
            &ctx,
            &deps,
            "my-gw",
            Some("https://gw.example/v1/"),
            Some(FormatArg::Messages),
        )
        .unwrap();
        let text = config_text(&ctx);
        assert!(
            text.contains("base_url = \"https://gw.example/v1\""),
            "{text}"
        );
        assert!(text.contains("format = \"messages\""), "{text}");
        assert!(text.contains("key_env = \"MY_GW_API_KEY\""), "{text}");
        let cfg = load_config(&ctx).unwrap();
        assert_eq!(
            cfg.providers["my-gw"].base_url.as_deref(),
            Some("https://gw.example/v1")
        );

        // Interactive: the questions are asked when the flags are missing.
        let ui = Scripted::new(true, &["http://gw.invalid:9/v1", ""], &["k"]);
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &|_| None,
        };
        prepare(&ctx, &deps, "second", None, None).unwrap();
        let cfg = load_config(&ctx).unwrap();
        assert_eq!(
            cfg.providers["second"].format,
            Some(config::WireFormat::ChatCompletions)
        );
        assert_eq!(keychain.get("second").as_deref(), Some("k"));
    }

    #[test]
    fn a_default_provider_takes_no_address_and_no_key_source() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "OPENROUTER_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &FakeKeychain::default(),
            env: &env,
        };
        for (url, format) in [
            (Some("https://x.example/v1"), None),
            (None, Some(FormatArg::Messages)),
            (Some("https://x.example/v1"), Some(FormatArg::Messages)),
        ] {
            let err = prepare(&ctx, &deps, "openrouter", url, format).unwrap_err();
            assert_eq!(
                err,
                "openrouter is a default provider; its address cannot be changed; next: add your own endpoint under another id with teff provider add <id> --base-url <url> --format <format>"
            );
        }
        assert_eq!(config_text(&ctx), "", "a refused add writes nothing");
        prepare(&ctx, &deps, "openrouter", None, None).unwrap();

        let only_key =
            "openrouter is a default provider; only its key can be changed; next: change the key with teff provider add openrouter";
        assert_eq!(set_base_url(&ctx, "openrouter", "https://x.example/v1").unwrap_err(), only_key);
        assert_eq!(set_key_env(&ctx, "openrouter", "MY_VAR").unwrap_err(), only_key);
        assert!(!config_text(&ctx).contains("x.example") && !config_text(&ctx).contains("MY_VAR"));

        // A custom provider stays editable.
        prepare(&ctx, &deps, "my-gw", Some("https://gw.example/v1"), Some(FormatArg::Messages)).unwrap_err();
        assert!(set_base_url(&ctx, "my-gw", "https://other.example/v1").is_ok());
        assert!(set_key_env(&ctx, "my-gw", "MY_GW_KEY").is_ok());
        let rows = provider_rows(&ctx, &deps).unwrap();
        let default = |id: &str| rows.iter().find(|r| r.id == id).map(|r| r.default);
        assert_eq!((default("openrouter"), default("my-gw")), (Some(true), Some(false)));
    }

    #[test]
    fn setup_offers_the_gateway_providers_after_openrouter() {
        assert_eq!(&SETUP_FIRST[..3], ["openrouter", "vercel", "typesafe"]);
        let catalogue = catalogue::embedded();
        assert!(SETUP_FIRST.iter().all(|id| catalogue.is_default(id)));
    }

    #[test]
    fn list_shows_where_the_key_is_never_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        keychain
            .0
            .borrow_mut()
            .insert("deepseek".into(), KEY.into());
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "OPENROUTER_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &env,
        };
        prepare(&ctx, &deps, "openrouter", None, None).unwrap();
        prepare(&ctx, &deps, "deepseek", None, None).unwrap();
        prepare(&ctx, &deps, "moonshotai", None, None).unwrap_err();

        let lines = list_lines(&statuses(&ctx, &deps).unwrap(), SystemTime::now());
        let text = lines.join("\n");
        assert!(
            text.contains("env OPENROUTER_API_KEY") && text.contains("keychain"),
            "{text}"
        );
        assert!(text.contains("never checked"), "{text}");
        assert!(
            !text.contains(KEY) && !text.contains(&KEY[KEY.len() - 8..]),
            "{text}"
        );
        // Nothing under the home holds the key either.
        for entry in walk(ctx.home.root()) {
            let body = std::fs::read(&entry).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&body).contains(&KEY[KEY.len() - 8..]),
                "{} holds the key",
                entry.display()
            );
        }
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    #[test]
    fn rm_asks_then_removes_the_section_the_key_and_the_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        std::fs::write(
            ctx.home.config_toml(),
            "# mine\n[general]\nupdate_check = false\n\n[providers.keep]\nbase_url = \"https://k.example/v1\"\nformat = \"gemini\"\n",
        )
        .unwrap();
        let keychain = FakeKeychain::default();
        let env = |name: &str| (name == "DEEPSEEK_API_KEY").then(|| KEY.to_string());
        let ui = Scripted::new(false, &[], &[]);
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &env,
        };
        prepare(&ctx, &deps, "deepseek", None, None).unwrap();
        keychain
            .0
            .borrow_mut()
            .insert("deepseek".into(), "stored".into());
        let mut file = CapabilityFile::default();
        let record = probe::CapabilityRecord {
            checked_at: 1,
            streaming: true,
            tool_calls: true,
            decisions: None,
            parallel_tool_calls: None,
            usage_fields: vec![],
            format: WireFormat::ChatCompletions,
            error: None,
        };
        file.insert("deepseek", "m", record);
        file.save(&ctx.capabilities_path()).unwrap();

        // Not a terminal and no --yes: nothing is removed.
        assert!(remove(&ctx, &deps, "deepseek", false).is_err());
        // A terminal where the answer is no: kept.
        let no = Scripted::new(true, &["n"], &[]);
        let ask = Deps {
            ui: &no,
            keychain: &keychain,
            env: &env,
        };
        remove(&ctx, &ask, "deepseek", false).unwrap();
        assert!(config_text(&ctx).contains("[providers.deepseek]"));
        assert!(keychain.get("deepseek").is_some());

        let yes = Scripted::new(true, &["y"], &[]);
        let ask = Deps {
            ui: &yes,
            keychain: &keychain,
            env: &env,
        };
        remove(&ctx, &ask, "deepseek", false).unwrap();
        let text = config_text(&ctx);
        assert!(!text.contains("deepseek"), "{text}");
        assert!(
            text.contains("# mine") && text.contains("[providers.keep]") && text.contains("gemini"),
            "{text}"
        );
        assert!(keychain.get("deepseek").is_none());
        assert!(
            CapabilityFile::load(&ctx.capabilities_path())
                .last_check("deepseek")
                .is_none()
        );
        // The environment variable is the caller's.
        assert_eq!(env("DEEPSEEK_API_KEY").as_deref(), Some(KEY));
        assert!(
            remove(&ctx, &deps, "deepseek", true)
                .unwrap_err()
                .contains("not configured")
        );
    }

    #[test]
    fn section_removal_handles_sub_tables_comments_and_odd_layouts() {
        let text = "[providers.a]\nbase_url = \"x\"\n\n[providers.a.models.\"v/m\"]\nprice_input = 1.0\n\n# next\n[providers.ab]\nformat = \"gemini\"\n[judge]\nconcurrency = 2\n";
        let out = remove_section(text, "a").unwrap().unwrap();
        assert_eq!(
            out,
            "# next\n[providers.ab]\nformat = \"gemini\"\n[judge]\nconcurrency = 2\n"
        );
        assert_eq!(remove_section(text, "zzz").unwrap(), None);
        // A layout the line scan cannot see is refused, not half-edited.
        let dotted = "[providers]\na.base_url = \"x\"\n";
        assert!(remove_section(dotted, "a").is_err());
        assert_eq!(table_path("  [[hooks]]"), Some(vec!["hooks".to_string()]));
        assert_eq!(
            table_path("[providers.\"a.b\".models]"),
            Some(vec!["providers".into(), "a.b".into(), "models".into()])
        );
        assert_eq!(table_path("key = [1]"), None);
    }

    fn status(id: &str, key: Option<KeySource>, last: Option<LastCheck>) -> Status {
        Status {
            id: id.into(),
            local: false,
            key_vars: vec![format!("{}_API_KEY", id.to_ascii_uppercase())],
            key,
            from_file: false,
            masked: None,
            base_url: String::new(),
            last,
        }
    }

    #[test]
    fn doctor_reports_key_source_and_check_age() {
        use crate::cmd::doctor::CheckStatus::{Fail, Ok as Good, Warn};
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 86_400);
        let at = |days: u64| probe::unix_secs(now) - days * 86_400;
        let env = || Some(KeySource::Env("A_API_KEY".into()));
        let rows = [
            status(
                "a",
                env(),
                Some(LastCheck {
                    at: at(1),
                    ok: true,
                }),
            ),
            status("b", env(), None),
            status(
                "c",
                env(),
                Some(LastCheck {
                    at: at(8),
                    ok: true,
                }),
            ),
            status(
                "d",
                Some(KeySource::Keychain),
                Some(LastCheck {
                    at: at(1),
                    ok: false,
                }),
            ),
            status("e", None, None),
        ];
        let results = doctor_results("provider", &rows, now);
        let statuses: Vec<_> = results.iter().map(|r| r.status).collect();
        assert_eq!(statuses, [Good, Warn, Warn, Warn, Fail]);
        assert!(
            results[0].detail.contains("env A_API_KEY") && results[0].detail.contains("1d ago")
        );
        assert!(results[1].detail.contains("never checked"));
        assert!(results[2].detail.contains("older than 7 days"));
        assert!(results[3].detail.contains("keychain") && results[3].detail.contains("failed"));
        assert!(results[4].detail.contains("E_API_KEY"));
        assert_eq!(doctor_results("provider", &[], now)[0].status, Warn);
    }

    /// Serves `GET .../models` and `POST .../chat/completions` for a couple of connections.
    fn mock_gateway() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).unwrap_or(0);
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        if n == 0 { break } else { continue }
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap_or(0))
                        })
                        .unwrap_or(0usize);
                    if body.len() >= length || n == 0 {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf).to_string();
                let body = if request.starts_with("GET /v1/models") {
                    "{\"data\":[{\"id\":\"tiny\"}]}".to_string()
                } else {
                    [
                        r#"{"id":"c","model":"tiny","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"report","arguments":"{\"status\":\"ok\"}"}}]},"finish_reason":null}]}"#,
                        r#"{"id":"c","model":"tiny","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":12,"completion_tokens":5}}"#,
                    ]
                    .iter()
                    .map(|c| format!("data: {c}\n\n"))
                    .collect::<String>()
                        + "data: [DONE]\n\n"
                };
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        base
    }

    #[tokio::test]
    async fn add_then_check_writes_capabilities_and_doctor_sees_them() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let base = mock_gateway();
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "TINY_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &env,
        };
        let cmd = ProviderCommand::Add {
            id: "tiny".into(),
            base_url: Some(base),
            format: Some(FormatArg::ChatCompletions),
        };
        // The gateway lists one model the catalogue does not know; --model-less check falls
        // back to the first model it reports.
        let ok = execute(&ctx, &deps, cmd).await.unwrap();
        assert!(ok);

        let file = CapabilityFile::load(&ctx.capabilities_path());
        let record = file.get("tiny", "tiny").expect("the model that was probed");
        assert!(record.streaming && record.tool_calls && record.error.is_none());
        assert_eq!(record.usage_fields, ["input", "output"]);
        let statuses = statuses(&ctx, &deps).unwrap();
        let results = doctor_results("provider", &statuses, SystemTime::now());
        assert_eq!(
            results[0].status,
            crate::cmd::doctor::CheckStatus::Ok,
            "{}",
            results[0].detail
        );
        let text = list_lines(&statuses, SystemTime::now()).join("\n");
        assert!(
            text.contains("tiny") && text.contains("env TINY_API_KEY") && text.contains("ok,"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn check_without_a_key_fails_and_names_the_variable() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        set_global(&ctx, "providers.nokey.base_url", "https://nokey.invalid/v1").unwrap();
        set_global(&ctx, "providers.nokey.format", "chat_completions").unwrap();
        set_global(&ctx, "providers.nokey.key_env", "NOKEY_API_KEY").unwrap();
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &|_| None,
        };
        assert!(
            !check(&ctx, &deps, None, ProbeOptions::default(), false)
                .await
                .unwrap()
        );
        assert!(
            !CapabilityFile::load(&ctx.capabilities_path())
                .of_provider("nokey")
                .any(|_| true)
        );
        let err = check(&ctx, &deps, Some("nope"), ProbeOptions::default(), false)
            .await
            .unwrap_err();
        assert!(err.contains("unknown provider"), "{err}");
    }

    /// Answers every request with 401 and the request's Authorization header in the body, the
    /// way some gateways echo a bad key back.
    fn echoing_gateway() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // `127.1` reaches the same socket but is not a host the catalogue calls local, so a key is needed.
        let base = format!("http://127.1:{}/v1", listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !String::from_utf8_lossy(&buf).contains("\r\n\r\n") {
                    let n = socket.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let request = String::from_utf8_lossy(&buf).to_string();
                let auth = request
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().starts_with("authorization:").then(|| l[14..].trim().to_string()))
                    .unwrap_or_default();
                let body = format!("{{\"error\":{{\"message\":\"invalid key {auth}\"}}}}");
                let reply = format!(
                    "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        base
    }

    #[test]
    fn redact_replaces_every_copy_of_the_key_with_its_mask() {
        let key = Secret::new(KEY);
        assert_eq!(
            redact(&format!("bad {KEY}, again {KEY}"), Some(&key)),
            format!("bad {m}, again {m}", m = keys::mask(KEY))
        );
        assert_eq!(redact("nothing", None), "nothing");
    }

    #[tokio::test]
    async fn a_known_key_never_appears_in_full_in_add_check_or_list() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let base = echoing_gateway();
        let keychain = FakeKeychain::default();
        // typed into the hidden prompt: the keychain path
        let ui = Scripted::new(true, &[], &[KEY]);
        let deps = Deps {
            ui: &ui,
            keychain: &keychain,
            env: &|_| None,
        };
        let add = ProviderCommand::Add {
            id: "echogw".into(),
            base_url: Some(base.clone()),
            format: Some(FormatArg::ChatCompletions),
        };
        assert!(!execute(&ctx, &deps, add).await.unwrap(), "the gateway refuses the key");
        let check = ProviderCommand::Check {
            id: Some("echogw".into()),
            model: Some("m".into()),
            refresh_catalogue: false,
        };
        assert!(!execute(&ctx, &deps, check).await.unwrap());
        assert!(execute(&ctx, &deps, ProviderCommand::List).await.unwrap());

        let out = ui.out.borrow().join("\n");
        assert!(!out.contains(KEY), "the key was printed:\n{out}");
        assert!(out.contains(&keys::tag(&Secret::new(KEY))), "list shows the tag:\n{out}");
        assert!(out.contains("fail"), "{out}");

        // the same key from the environment
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "ECHOGW_API_KEY").then(|| KEY.to_string());
        let deps = Deps {
            ui: &ui,
            keychain: &FakeKeychain::default(),
            env: &env,
        };
        let check = ProviderCommand::Check {
            id: Some("echogw".into()),
            model: Some("m".into()),
            refresh_catalogue: false,
        };
        execute(&ctx, &deps, check).await.unwrap();
        execute(&ctx, &deps, ProviderCommand::List).await.unwrap();
        let out = ui.out.borrow().join("\n");
        assert!(!out.contains(KEY), "the key was printed:\n{out}");
        assert!(out.contains("env ECHOGW_API_KEY"), "{out}");
        assert!(!config_text(&ctx).contains(KEY));
    }

    // ---- the TUI add flow ----

    #[test]
    fn env_key_var_names_the_variable_that_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let set = |name: &str| (name == "OPENROUTER_API_KEY" || name == "MY_GW_API_KEY").then(|| KEY.to_string());
        assert_eq!(env_key_var(&ctx, &set, "openrouter").as_deref(), Some("OPENROUTER_API_KEY"));
        assert_eq!(env_key_var(&ctx, &set, "my-gw").as_deref(), Some("MY_GW_API_KEY"), "a custom id reads ID_API_KEY");
        assert_eq!(env_key_var(&ctx, &set, "deepseek"), None);
        let blank = |_: &str| Some("  ".to_string());
        assert_eq!(env_key_var(&ctx, &blank, "openrouter"), None, "an empty variable is not a key");
    }

    #[test]
    fn the_key_tail_shows_four_characters_of_a_long_key_and_none_of_a_short_one() {
        assert_eq!(key_tail(KEY), "cdef");
        assert_eq!(key_tail(&format!("  {KEY}\n")), "cdef");
        assert_eq!(key_tail("short-key"), "…");
    }

    #[test]
    fn add_key_says_where_a_pasted_key_went_and_never_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let deps = Deps { ui: &ui, keychain: &keychain, env: &|_| None };
        add_section(&ctx, &deps, "deepseek", None, None).unwrap();
        let (sentence, stored) = add_key(&ctx, &deps, "deepseek", Some(&format!("  {KEY} "))).unwrap();
        assert_eq!(sentence, "API key saved for deepseek (ends cdef), stored the key in the OS keychain");
        assert!(stored && !sentence.contains(KEY));
        assert_eq!(keychain.0.borrow().get("deepseek").map(String::as_str), Some(KEY));
        assert!(ui.out.borrow().is_empty(), "the CLI lines stay out of the TUI flow");
        assert!(!config_text(&ctx).contains(KEY));
    }

    #[test]
    fn add_key_uses_the_environment_without_storing_and_refuses_when_there_is_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let env = |name: &str| (name == "DEEPSEEK_API_KEY").then(|| KEY.to_string());
        let deps = Deps { ui: &ui, keychain: &keychain, env: &env };
        add_section(&ctx, &deps, "deepseek", None, None).unwrap();
        let (sentence, stored) = add_key(&ctx, &deps, "deepseek", None).unwrap();
        assert_eq!(sentence, "Using DEEPSEEK_API_KEY from your environment; nothing was stored");
        assert!(!stored && keychain.0.borrow().is_empty());
        assert!(!sentence.contains(KEY));

        let bare = Deps { ui: &ui, keychain: &keychain, env: &|_| None };
        add_section(&ctx, &bare, "moonshotai", None, None).unwrap();
        assert_eq!(
            add_key(&ctx, &bare, "moonshotai", Some("  ")).unwrap_err(),
            "no key entered; next: run teff provider add moonshotai again and enter the key, or set MOONSHOT_API_KEY in your environment"
        );
    }

    #[test]
    fn add_key_refusal_names_the_providers_own_key_variable() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(&dir);
        set_global(&ctx, "providers.corp.base_url", "https://corp.invalid/v1").unwrap();
        set_global(&ctx, "providers.corp.format", "chat_completions").unwrap();
        set_global(&ctx, "providers.corp.key_env", "MY_CORP_TOKEN").unwrap();
        let keychain = FakeKeychain::default();
        let ui = Scripted::new(false, &[], &[]);
        let deps = Deps { ui: &ui, keychain: &keychain, env: &|_| None };
        let err = add_key(&ctx, &deps, "corp", None).unwrap_err();
        assert!(err.contains("set MY_CORP_TOKEN in your environment"), "{err}");
    }

    #[test]
    fn the_check_sentence_counts_models_or_gives_the_reason() {
        let ok = |models| Checked { id: "mine".into(), models, failure: None };
        assert_eq!(check_text(&ok(Some(3)), true), "Checked mine: 3 models");
        assert_eq!(check_text(&ok(Some(1)), true), "Checked mine: 1 model");
        let bad = Checked { id: "mine".into(), models: None, failure: Some("connection refused".into()) };
        assert_eq!(check_text(&bad, true), "Check failed for mine: connection refused (the key is saved)");
        assert_eq!(check_text(&bad, false), "Check failed for mine: connection refused (the provider is added)");
    }
}
