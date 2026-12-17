//! `teff setup [--offline <dir>]`.
//!
//! Installs the `~/.teff` layout, default configuration, bundled RTK binary,
//! and the default model.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use teff_core::config::{self, TeffHome};

use crate::fetch::{self, FetchError};
use crate::release;
use crate::rtk_update::{self, Owner};

const RTK_TOML: &str = include_str!("../../assets/rtk.toml");

/// Debug builds only: a path to a TOML file that replaces the embedded RTK pins, so tests
/// can install a synthetic archive. Release builds never read it.
#[cfg(debug_assertions)]
pub const RTK_PINS_ENV: &str = "TEFF_RTK_PINS";

#[derive(Debug, serde::Deserialize)]
pub struct RtkPins {
    pub version: String,
    #[serde(default = "default_rtk_source")]
    pub source: String,
    pub targets: BTreeMap<String, RtkTargetPin>,
}

const RTK_SOURCE: &str = "https://github.com/rtk-ai/rtk";

fn default_rtk_source() -> String {
    RTK_SOURCE.to_string()
}

/// Parses an RTK pins file; `source` must be a non-empty http(s) URL.
fn parse_rtk_pins(text: &str) -> Result<RtkPins, String> {
    let pins: RtkPins = toml::from_str(text).map_err(|e| e.to_string())?;
    let rest = pins.source.strip_prefix("https://").or_else(|| pins.source.strip_prefix("http://"));
    if rest.is_none_or(|r| r.trim_matches('/').is_empty()) {
        return Err(format!("`source` must be an http(s) URL, got `{}`", pins.source));
    }
    Ok(pins)
}

#[derive(Debug, serde::Deserialize)]
pub struct RtkTargetPin {
    pub asset: String,
    pub sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("store error: {0}")]
    Store(#[from] teff_store::StoreError),
    #[error("config error: {0}")]
    Config(#[from] config::ConfigError),
    #[error("fetch error: {0}")]
    Fetch(#[from] FetchError),
    #[error("setup failed: {0}")]
    Message(String),
}

pub type Result<T, E = SetupError> = std::result::Result<T, E>;

pub struct SetupContext {
    pub home: TeffHome,
    pub offline: Option<PathBuf>,
    client: OnceLock<reqwest::Client>,
    rt: tokio::runtime::Runtime,
}

impl SetupContext {
    /// Builds the context, with the runtime its downloads run on. [`SetupContext::block_on`]
    /// must be called from a thread that is not inside another Tokio runtime.
    pub fn new(home: TeffHome, offline: Option<PathBuf>) -> Result<Self> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| SetupError::Message(e.to_string()))?;
        Ok(Self {
            home,
            offline,
            client: OnceLock::new(),
            rt,
        })
    }

    /// The HTTP client, built on first use: loading the system's TLS roots takes about a
    /// second, which an offline or already complete setup must not pay.
    pub fn client(&self) -> Result<&reqwest::Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| SetupError::Message(e.to_string()))?;
        Ok(self.client.get_or_init(|| client))
    }

    pub fn block_on<F: Future>(&self, fut: F) -> F::Output {
        self.rt.block_on(fut)
    }
}

/// Extensible step interface so later deliverables (such as `01-providers/04-provider-cli`)
/// can append steps without rewriting the setup flow.
pub trait SetupStep: Send + Sync {
    fn name(&self) -> &'static str;
    fn run(&self, ctx: &SetupContext) -> Result<()>;
    /// The command that retries this step alone, shown when it failed.
    fn retry(&self) -> &'static str {
        "teff setup"
    }
}

/// A path printed with one separator style (a `TEFF_HOME` written with `/` on Windows plus
/// joined file names would otherwise mix them).
pub fn native(path: &Path) -> PathBuf {
    path.components().collect()
}

pub fn current_target_triple() -> &'static str {
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        "x86_64-pc-windows-msvc"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "macos"))]
    {
        "x86_64-apple-darwin"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    {
        "aarch64-apple-darwin"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", not(target_env = "musl")))]
    {
        "x86_64-unknown-linux-gnu"
    }
    #[cfg(all(target_arch = "x86_64", target_os = "linux", target_env = "musl"))]
    {
        "x86_64-unknown-linux-musl"
    }
    #[cfg(all(target_arch = "aarch64", target_os = "linux"))]
    {
        "aarch64-unknown-linux-gnu"
    }
}

pub fn rtk_binary_name() -> &'static str {
    if cfg!(windows) {
        "rtk.exe"
    } else {
        "rtk"
    }
}

pub fn load_rtk_pins() -> RtkPins {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(RTK_PINS_ENV) {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{RTK_PINS_ENV} {}: {e}", Path::new(&path).display()));
        return parse_rtk_pins(&text).unwrap_or_else(|e| panic!("{RTK_PINS_ENV}: {e}"));
    }
    parse_rtk_pins(RTK_TOML).expect("embedded rtk.toml is valid")
}

pub struct StepLayoutAndDefaults;
impl SetupStep for StepLayoutAndDefaults {
    fn name(&self) -> &'static str {
        "layout and defaults"
    }

    fn run(&self, ctx: &SetupContext) -> Result<()> {
        ctx.home.ensure()?;
        let written = config::write_defaults(&ctx.home)?;
        for path in written {
            println!("wrote {}", native(&path).display());
        }
        Ok(())
    }
}

pub struct StepRtk;
impl SetupStep for StepRtk {
    fn name(&self) -> &'static str {
        "rtk"
    }

    fn run(&self, ctx: &SetupContext) -> Result<()> {
        let pins = load_rtk_pins();
        let bin_name = rtk_binary_name();
        let rtk_path = ctx.home.bin().join(bin_name);

        // `adopt`: a binary without teff's marker is taken over only when it is the pinned one.
        let adopt = match rtk_update::owner(&ctx.home) {
            Owner::Ours(marker) if rtk_update::at_least(&marker.version, &pins.version) => return Ok(()),
            Owner::Ours(_) | Owner::Absent => false,
            Owner::Yours => {
                if !check_rtk_version(&rtk_path, &pins.version) {
                    println!("rtk at {} is not teff's own; left as it is", native(&rtk_path).display());
                    return Ok(());
                }
                true
            }
        };

        let triple = current_target_triple();
        let target_pin = pins.targets.get(triple).or_else(|| {
            if triple == "x86_64-unknown-linux-musl" {
                pins.targets.get("x86_64-unknown-linux-gnu")
            } else if triple == "x86_64-unknown-linux-gnu" {
                pins.targets.get("x86_64-unknown-linux-musl")
            } else {
                None
            }
        }).ok_or_else(|| SetupError::Message(format!("no RTK pin for target triple {triple}")))?;
        if !target_pin.asset.starts_with(rtk_update::OSS_PREFIX) {
            return Err(SetupError::Message(format!(
                "refusing RTK file '{}': only files starting with {} are installed",
                target_pin.asset,
                rtk_update::OSS_PREFIX
            )));
        }

        let temp_archive = ctx.home.bin().join(format!(".tmp-{}", target_pin.asset));

        if let Some(offline_dir) = &ctx.offline {
            let mut archive_path = offline_dir.join(&target_pin.asset);
            if !archive_path.exists() {
                // Also search directly inside offline_dir for any matching open-edition archive
                if let Ok(entries) = std::fs::read_dir(offline_dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.starts_with(rtk_update::OSS_PREFIX) && (name.ends_with(".zip") || name.ends_with(".tar.gz")) {
                            archive_path = entry.path();
                            break;
                        }
                    }
                }
            }
            if !archive_path.is_file() {
                return Err(SetupError::Message(format!(
                    "offline RTK archive '{}' not found in {}",
                    target_pin.asset,
                    offline_dir.display()
                )));
            }

            fetch::copy_and_verify(&archive_path, &temp_archive, &target_pin.sha256, None)?;
        } else {
            let tag = if pins.version.starts_with('v') {
                pins.version.clone()
            } else {
                format!("v{}", pins.version)
            };
            let url = release::rtk_asset_url(&pins.source, &tag, &target_pin.asset);
            ctx.block_on(fetch::download_file(
                ctx.client()?,
                &url,
                &temp_archive,
                &target_pin.sha256,
                None,
            ))?;
        }

        let stage = ctx.home.bin().join(".rtk-install");
        let _ = std::fs::remove_dir_all(&stage);
        let unpacked = fetch::unpack_binary(&temp_archive, &stage, bin_name);
        let _ = std::fs::remove_file(&temp_archive);
        let result = match unpacked {
            Ok(path) => place_rtk(ctx, &pins, &target_pin.sha256, &path, &rtk_path, adopt),
            Err(e) => Err(e.into()),
        };
        let _ = std::fs::remove_dir_all(&stage);
        result
    }
}

/// Moves the unpacked binary into place (or only writes the marker when adopting) and records the install.
fn place_rtk(
    ctx: &SetupContext,
    pins: &RtkPins,
    archive_sha256: &str,
    unpacked: &Path,
    rtk_path: &Path,
    adopt: bool,
) -> Result<()> {
    let unpacked_sha = fetch::sha256_file(unpacked).map_err(|e| SetupError::Message(e.to_string()))?;
    if adopt {
        let installed_sha = fetch::sha256_file(rtk_path).map_err(|e| SetupError::Message(e.to_string()))?;
        if !installed_sha.eq_ignore_ascii_case(&unpacked_sha) {
            println!("rtk at {} is not teff's own; left as it is", native(rtk_path).display());
            return Ok(());
        }
    } else {
        fetch::rename_retry(unpacked, rtk_path).map_err(|e| SetupError::Message(format!("{}: {e}", rtk_path.display())))?;
    }
    let marker = rtk_update::Marker::new(&pins.version, archive_sha256, &unpacked_sha, &pins.source);
    rtk_update::write_marker(&ctx.home, &marker).map_err(|e| SetupError::Message(e.to_string()))?;
    if adopt {
        println!("rtk {} at {} is now kept current by teff", pins.version, native(rtk_path).display());
    } else {
        let from = if ctx.offline.is_some() { " from offline archive" } else { "" };
        println!("installed rtk {}{from} to {}", pins.version, native(rtk_path).display());
    }
    Ok(())
}

fn check_rtk_version(rtk_path: &Path, expected_version: &str) -> bool {
    if !rtk_path.is_file() {
        return false;
    }
    match std::process::Command::new(rtk_path).arg("--version").output() {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout);
            s.contains(expected_version)
        }
        _ => false,
    }
}

pub fn default_steps() -> Vec<Box<dyn SetupStep>> {
    vec![
        Box::new(StepLayoutAndDefaults),
        Box::new(StepRtk),
        Box::new(crate::provider_cmd::StepProvider),
        Box::new(crate::cmd::judge_step::StepJudge),
        Box::new(StepDefaultModel),
    ]
}

pub fn run(offline: Option<&Path>) -> std::process::ExitCode {
    match run_inner(offline) {
        Ok(failed) if failed.is_empty() => std::process::ExitCode::SUCCESS,
        Ok(failed) => {
            eprintln!("{}", failure_line(&failed));
            std::process::ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("teff setup: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// A step that failed and the command that retries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub step: &'static str,
    pub retry: &'static str,
}

/// Runs every step, even after one fails (a missing release asset must not block the provider
/// and default-model steps): a failure prints `warning  {step}: {error}` and is returned.
pub fn run_steps(steps: &[Box<dyn SetupStep>], ctx: &SetupContext) -> Vec<Failed> {
    let mut failed = Vec::new();
    for step in steps {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.run(ctx)))
            .unwrap_or_else(|_| Err(SetupError::Message("the step panicked".into())));
        if let Err(e) = outcome {
            eprintln!("warning  {}: {e}", step.name());
            failed.push(Failed {
                step: step.name(),
                retry: step.retry(),
            });
        }
    }
    failed
}

/// The last line of a setup with failures: each failed step and its retry command.
pub fn failure_line(failed: &[Failed]) -> String {
    let items: Vec<String> = failed
        .iter()
        .map(|f| format!("{} (retry: {})", f.step, f.retry))
        .collect();
    format!("teff setup: failed steps: {}", items.join(", "))
}

fn run_inner(offline: Option<&Path>) -> Result<Vec<Failed>> {
    let home = TeffHome::resolve()?;
    let ctx = SetupContext::new(home, offline.map(|p| p.to_path_buf()))?;

    // The steps block on the context's runtime, which cannot start inside another one: run
    // them on a thread of their own, so this works from any caller.
    std::thread::scope(|scope| {
        scope
            .spawn(|| run_steps(&default_steps(), &ctx))
            .join()
            .map_err(|_| SetupError::Message("a setup step panicked".into()))
    })
}

/// After the provider step: when `roles.default` is empty and a configured provider has a
/// tool-capable model, offer it as the default model of every role (ADR 0006 A.1).
pub struct StepDefaultModel;
impl SetupStep for StepDefaultModel {
    fn name(&self) -> &'static str {
        "default model"
    }

    fn retry(&self) -> &'static str {
        "teff config workflow.roles.default <provider/model>"
    }

    fn run(&self, ctx: &SetupContext) -> Result<()> {
        let launch = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let project = teff_store::project::discover(&launch)?;
        let library = teff_store::Library::open(&ctx.home)?;
        let (settings, _) = config::load_with_sources(&ctx.home, &project, &library, &launch)?;
        if !settings.workflow.roles.default.is_empty() {
            return Ok(());
        }
        let providers = teff_core::providers::provider_settings(&settings.config);
        let Ok(registry) = teff_provider::Registry::load(&ctx.home.cache(), &providers) else {
            return Ok(());
        };
        let key_found = |e: &teff_provider::ProviderEntry| teff_provider::keys::lookup(&e.id, &e.key_env).is_some();
        let answers = |e: &teff_provider::ProviderEntry| local_answers(ctx, e);
        let available = |e: &teff_provider::ProviderEntry| available_without_section(e, &key_found, &answers);
        let Some(model) = default_offer(&settings.config, &registry, &available) else {
            return Ok(());
        };
        use std::io::{BufRead, IsTerminal, Write};
        if !std::io::stdin().is_terminal() {
            println!(
                "no default model; set one with `teff config workflow.roles.default {model}`"
            );
            return Ok(());
        }
        print!("Use {model} as the default model for every role? [Y/n] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        if matches!(answer.trim().to_ascii_lowercase().as_str(), "" | "y" | "yes") {
            let path = config::set(
                &ctx.home,
                &project,
                "workflow.roles.default",
                &model,
                config::Target::Global,
            )?;
            println!("wrote workflow.roles.default to {}", native(&path).display());
        } else {
            println!("no default model; set one later with /model default");
        }
        Ok(())
    }
}

/// Whether a provider with no `[providers.<id>]` section counts as configured: a remote one
/// needs a key `key_found` finds, a local one a server that `answers`. A local catalogue
/// provider is never offered just for being in the catalogue.
pub fn available_without_section(
    entry: &teff_provider::ProviderEntry,
    key_found: &dyn Fn(&teff_provider::ProviderEntry) -> bool,
    answers: &dyn Fn(&teff_provider::ProviderEntry) -> bool,
) -> bool {
    if entry.local { answers(entry) } else { key_found(entry) }
}

/// How long a local server gets to answer the setup probe.
const LOCAL_PROBE: std::time::Duration = std::time::Duration::from_secs(1);

/// `GET {base_url}/models` gets any HTTP answer within [`LOCAL_PROBE`].
pub fn local_answers(ctx: &SetupContext, entry: &teff_provider::ProviderEntry) -> bool {
    let Ok(client) = ctx.client() else {
        return false;
    };
    let url = format!("{}/models", entry.base_url.trim_end_matches('/'));
    ctx.block_on(async { client.get(&url).timeout(LOCAL_PROBE).send().await.is_ok() })
}

/// The model to offer as the default: of the configured providers (a `[providers.<id>]`
/// section, or `has_key` true: see [`available_without_section`]), the tool-capable models,
/// cheapest first (free models first), then by provider and model id.
pub fn default_offer(
    cfg: &config::Config,
    registry: &teff_provider::Registry,
    has_key: &dyn Fn(&teff_provider::ProviderEntry) -> bool,
) -> Option<String> {
    let mut best: Option<(f64, String)> = None;
    for entry in registry.providers() {
        if !cfg.providers.contains_key(&entry.id) && !has_key(entry) {
            continue;
        }
        for m in entry.models.iter().filter(|m| m.caps.tools) {
            let cost = m.price.map_or(f64::MAX, |p| p.input + p.output);
            let id = format!("{}/{}", entry.id, m.id);
            if best.as_ref().is_none_or(|(c, b)| cost < *c || (cost == *c && id < *b)) {
                best = Some((cost, id));
            }
        }
    }
    best.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    const TARGETS: &str = "[targets.t]\nasset = \"a.zip\"\nsha256 = \"00\"\n";

    #[test]
    fn rtk_pins_default_the_source_and_reject_a_bad_one() {
        use super::{RTK_SOURCE, RTK_TOML, parse_rtk_pins};
        assert_eq!(parse_rtk_pins(RTK_TOML).unwrap().source, RTK_SOURCE);
        assert_eq!(parse_rtk_pins(&format!("version = \"1\"\n{TARGETS}")).unwrap().source, RTK_SOURCE);
        let ok = parse_rtk_pins(&format!("version = \"1\"\nsource = \"http://mirror.local/rtk\"\n{TARGETS}")).unwrap();
        assert_eq!(ok.source, "http://mirror.local/rtk");
        for bad in ["", "github.com/rtk-ai/rtk", "ftp://x/rtk", "https://", "/"] {
            let err = parse_rtk_pins(&format!("version = \"1\"\nsource = \"{bad}\"\n{TARGETS}")).unwrap_err();
            assert!(err.contains("source"), "{bad}: {err}");
        }
    }

    use super::*;
    use teff_core::config::{Config, Provider};

    fn cfg(ids: &[&str]) -> Config {
        let mut c = Config::default();
        for id in ids {
            let mut p = Provider {
                base_url: Some("https://x.example/v1".into()),
                format: Some(teff_provider::WireFormat::ChatCompletions),
                ..Default::default()
            };
            p.models.insert("m".into(), Default::default());
            c.providers.insert((*id).into(), p);
        }
        c
    }

    /// Records that it ran.
    struct Mark(&'static str, std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>);
    impl SetupStep for Mark {
        fn name(&self) -> &'static str {
            self.0
        }
        fn run(&self, _ctx: &SetupContext) -> Result<()> {
            self.1.lock().unwrap().push(self.0);
            Ok(())
        }
    }

    #[test]
    fn a_failing_download_step_does_not_stop_the_later_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("offline");
        std::fs::create_dir_all(&empty).unwrap();
        let home = TeffHome::at(tmp.path().join("home"));
        home.ensure().unwrap();
        // An offline folder with no assets: the RTK download fails.
        let ctx = SetupContext::new(home, Some(empty)).unwrap();
        let ran = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let steps: Vec<Box<dyn SetupStep>> = vec![
            Box::new(StepRtk),
            Box::new(Mark("provider", ran.clone())),
            Box::new(Mark("default model", ran.clone())),
        ];
        let failed = run_steps(&steps, &ctx);
        assert_eq!(*ran.lock().unwrap(), ["provider", "default model"]);
        assert_eq!(failed, [Failed { step: "rtk", retry: "teff setup" }]);
        assert_eq!(failure_line(&failed), "teff setup: failed steps: rtk (retry: teff setup)");
        assert_eq!(StepDefaultModel.retry(), "teff config workflow.roles.default <provider/model>");
    }

    #[test]
    fn a_local_catalogue_provider_without_a_section_or_a_server_is_not_offered() {
        let empty = Config::default();
        let reg = teff_core::providers::registry(&empty, teff_provider::catalogue::embedded()).unwrap();
        let local = reg
            .providers()
            .find(|p| p.local && p.models.iter().any(|m| m.caps.tools))
            .expect("a local catalogue provider with a tool model")
            .id
            .clone();
        // No local server answers; every remote provider has a key.
        let no_server: &dyn Fn(&teff_provider::ProviderEntry) -> bool = &|_| false;
        let keys: &dyn Fn(&teff_provider::ProviderEntry) -> bool = &|_| true;
        let available = |e: &teff_provider::ProviderEntry| available_without_section(e, keys, no_server);
        let offered = default_offer(&empty, &reg, &available).expect("a remote model is offered");
        let provider = offered.split_once('/').unwrap().0;
        assert!(!reg.providers().any(|p| p.id == provider && p.local), "offered a local model: {offered}");
        // No key anywhere and no local server: nothing to offer.
        let none: &dyn Fn(&teff_provider::ProviderEntry) -> bool = &|_| false;
        let available = |e: &teff_provider::ProviderEntry| available_without_section(e, none, no_server);
        assert_eq!(default_offer(&empty, &reg, &available), None);
        // The local server answers: its model counts.
        let answers = |e: &teff_provider::ProviderEntry| e.id == local;
        let available = |e: &teff_provider::ProviderEntry| available_without_section(e, none, &answers);
        let offered = default_offer(&empty, &reg, &available).unwrap();
        assert!(offered.starts_with(&format!("{local}/")), "{offered}");
        // A `[providers.<id>]` section counts with no server and no key.
        let mut sectioned = Config::default();
        sectioned.providers.insert(local.clone(), Provider::default());
        let reg = teff_core::providers::registry(&sectioned, teff_provider::catalogue::embedded()).unwrap();
        let available = |e: &teff_provider::ProviderEntry| available_without_section(e, none, no_server);
        let offered = default_offer(&sectioned, &reg, &available).unwrap();
        assert!(offered.starts_with(&format!("{local}/")), "{offered}");
    }

    #[test]
    fn the_local_probe_is_false_when_nothing_listens() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = SetupContext::new(TeffHome::at(tmp.path().join("home")), None).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let empty = Config::default();
        let reg = teff_core::providers::registry(&empty, teff_provider::catalogue::embedded()).unwrap();
        let mut entry = reg.providers().find(|p| p.local).expect("a local catalogue provider").clone();
        entry.base_url = format!("http://127.0.0.1:{port}/v1");
        assert!(!local_answers(&ctx, &entry));
        // A server that answers anything counts.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        entry.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
        });
        assert!(local_answers(&ctx, &entry));
        server.join().unwrap();
    }

    #[test]
    fn printed_paths_use_one_separator_style() {
        let mixed = Path::new("E:/Builds/home").join("config.toml");
        let shown = native(&mixed).display().to_string();
        assert!(!(shown.contains('/') && shown.contains('\\')), "{shown}");
    }

    #[test]
    fn offers_a_tool_model_of_a_configured_provider_only() {
        let none: &dyn Fn(&teff_provider::ProviderEntry) -> bool = &|_| false;
        let c = cfg(&["fixture"]);
        let reg = teff_core::providers::registry(&c, teff_provider::catalogue::embedded()).unwrap();
        assert_eq!(default_offer(&c, &reg, none).as_deref(), Some("fixture/m"));
        let empty = Config::default();
        let reg = teff_core::providers::registry(&empty, teff_provider::catalogue::embedded()).unwrap();
        assert_eq!(default_offer(&empty, &reg, none), None, "nothing configured, nothing offered");
        // A catalogue provider with a key offers one of its tool models, the cheapest.
        let (id, cheapest) = reg
            .providers()
            .find_map(|p| {
                let tools: Vec<_> = p.models.iter().filter(|m| m.caps.tools && m.price.is_some()).collect();
                let min = tools
                    .iter()
                    .map(|m| m.price.map(|p| p.input + p.output).unwrap())
                    .fold(f64::MAX, f64::min);
                (!tools.is_empty()).then(|| (p.id.clone(), min))
            })
            .expect("a catalogue provider with priced tool models");
        let keyed: &dyn Fn(&teff_provider::ProviderEntry) -> bool = &|e| e.id == id;
        let offered = default_offer(&empty, &reg, keyed).unwrap();
        let (p, m) = offered.split_once('/').unwrap();
        assert_eq!(p, id);
        let entry = reg.model(p, m).unwrap();
        assert!(entry.caps.tools);
        assert_eq!(entry.price.map(|p| p.input + p.output), Some(cheapest));
    }
}
