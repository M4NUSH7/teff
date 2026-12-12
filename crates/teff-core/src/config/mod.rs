//! Settings: `config.toml`, `workflow.json`, the instruction file and project trust (plan
//! sections 2, 6, 14). Later deliverables read typed values from [`Settings`] and never parse
//! these files themselves. Nothing here acts on a value.

mod agents;
pub mod cache;
mod checks;
#[allow(clippy::module_inception)]
mod config;
mod defaults;
mod edit;
mod instructions;
mod kernel;
pub mod layers;
mod merge;
pub mod migrate;
mod output;
pub mod profile;
pub mod removed;
pub mod rules;
pub mod schema;
mod trust;
pub mod vars;
mod workflow;
pub mod workflow_file;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

pub use agents::AgentsCfg;
pub use checks::{Checks, propose_checks};
pub use config::{
    ArchiveConfig, CacheSettings, CompileConfig, Config, Context, Difficulty, General, Harness, HarnessCell, Hook, HookEvent, JudgeConfig, JudgeConsent, McpServer, McpServers,
    MemoryMode, ModelOverride, OutputStyle, PermissionMode, Permissions, PromptBlocks, Provider, RecallWeights, Routing, ScreenKind, SieveConfig, SourceBand, SourcesConfig, Subagents,
    ToolDecision, WireFormat,
};
pub use defaults::{DEFAULT_CONFIG_TOML, DEFAULT_WORKFLOW_JSON, write_defaults};
pub use edit::{Target, set, show, show_origin};
pub use instructions::{Instructions, Loaded, find_instructions};
pub use kernel::KernelCfg;
pub use output::{OutputCfg, MaxOutput};
pub use teff_store::{Library, ProjectRef, TeffHome};
pub(crate) use trust::AGENT_SURFACE;
pub use trust::{TRUST_PIN, TrustState, approve, is_trusted_surface, trust_hash, trust_state};
pub use workflow::{
    Budget, CiCfg, CiCommandCfg, CiJenkinsCfg, Effort, Gate, Git, ModelRef, NoModel, RepoCfg,
    RepoCommandCfg, Review, Role, Roles, StageCfg, WavesCfg, Workflow, WorkflowRouting,
};

use merge::normalise_path;

/// Every error of this module.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}:{line}:{column}: {message}", path.display())]
    Parse {
        path: PathBuf,
        line: usize,
        column: usize,
        message: String,
    },
    #[error("{}:{line}:{col}: {msg}", file.display())]
    At {
        file: PathBuf,
        line: u32,
        col: u32,
        msg: String,
    },
    #[error("{}: {message}", path.display())]
    Invalid { path: PathBuf, message: String },
    #[error("{op} {}: {source}", path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("unknown key `{key}`{}", nearest_hint(nearest))]
    UnknownKey { key: String, nearest: Vec<String> },
    #[error("{}:{line}:{col}: {key} was removed; {}; run teff config upgrade", file.display(), removed_hint(to.as_deref(), note))]
    Removed {
        file: PathBuf,
        line: u32,
        col: u32,
        key: String,
        to: Option<String>,
        note: String,
    },
    #[error(transparent)]
    Store(#[from] teff_store::StoreError),
}

/// `use <to>` when the key has a replacement, else its note.
fn removed_hint(to: Option<&str>, note: &str) -> String {
    match to {
        Some(to) => format!("use {to}"),
        None => note.to_string(),
    }
}

fn nearest_hint(nearest: &[String]) -> String {
    if nearest.is_empty() {
        String::new()
    } else {
        format!("; nearest known keys: {}", nearest.join(", "))
    }
}

pub type Result<T, E = ConfigError> = std::result::Result<T, E>;

pub(crate) fn io(op: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> ConfigError {
    let path = normalise_path(path);
    move |source| ConfigError::Io { op, path, source }
}

/// Everything teff reads from settings files, merged and validated.
#[derive(Clone, Debug)]
pub struct Settings {
    pub config: Config,
    pub workflow: Workflow,
    pub instructions: Instructions,
    pub trust: TrustState,
    pub warnings: Vec<String>,
}

/// Which file set each merged leaf, keyed by dotted path; workflow keys carry the `workflow.`
/// prefix. A leaf no file set holds its default. Kept apart from [`Settings`] so that struct
/// stays as the spec states it.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    files: BTreeMap<String, String>,
    origins: BTreeMap<String, layers::Origin>,
    notes: Vec<String>,
}

impl Sources {
    /// The file that set `key`, `default` when none did. A file that sets a table without
    /// listing a key below it (an empty `[mcp.servers.docs]`) counts as the source of that key.
    pub fn of(&self, key: &str) -> &str {
        merge::source_of(&self.files, key).unwrap_or("default")
    }

    /// The layer, file and line that set `key`, `None` for a built-in default.
    pub fn origin(&self, key: &str) -> Option<&layers::Origin> {
        layers::nearest(&self.origins, key)
    }

    /// Notes that are not warnings: a version 1 workflow file was read, once per file per process.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }
}

/// One merged leaf as `teff config` prints it. A secret-shaped value (a `key_env` that is not a
/// variable name, a credential header) is already masked.
#[derive(Clone, Debug, PartialEq)]
pub struct Leaf {
    pub key: String,
    pub value: Value,
    pub source: String,
}

/// Every leaf of the typed config, then of the workflow, with its source.
pub fn leaves(settings: &Settings, sources: &Sources) -> Vec<Leaf> {
    let mut out = Vec::new();
    for (prefix, value) in [
        ("", to_json(&settings.config)),
        ("workflow", to_json(&settings.workflow)),
    ] {
        for (key, value) in merge::flatten(&value, prefix) {
            let source = sources.of(&key).to_string();
            let value = rules::display_value(&key, value);
            out.push(Leaf { key, value, source });
        }
    }
    out
}

// [SOT:config:hidden] `leaves` without the keys whose schema row is hidden (`/config`, bare `teff config`).
pub fn visible_leaves(settings: &Settings, sources: &Sources) -> Vec<Leaf> {
    let registry = schema::Registry::shared();
    let mut all = leaves(settings, sources);
    all.retain(|l| !registry.get(&l.key).is_some_and(|k| k.hidden));
    all
}

pub(crate) fn to_json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("settings types serialise to JSON")
}

/// The global directory, the project around `launch` and the library, as `teff config` needs
/// them.
pub fn locate(launch: &Path) -> Result<(TeffHome, ProjectRef, Library)> {
    let home = TeffHome::resolve()?;
    let project = teff_store::project::discover(launch)?;
    let library = Library::open(&home)?;
    Ok((home, project, library))
}

/// [`load_with_sources`] with the current directory as the launch directory when it lies inside
/// the project, else the project root.
pub fn load(home: &TeffHome, project: &ProjectRef, library: &Library) -> Result<Settings> {
    let launch = std::env::current_dir()
        .ok()
        .filter(|d| d.starts_with(&project.root))
        .unwrap_or_else(|| project.root.clone());
    Ok(load_with_sources(home, project, library, &launch)?.0)
}

/// [`load_with_session`] with the `--set` pairs the process was started with.
pub fn load_with_sources(
    home: &TeffHome,
    project: &ProjectRef,
    library: &Library,
    launch: &Path,
) -> Result<(Settings, Sources)> {
    load_with_session(home, project, library, launch, layers::session_overrides())
}

/// Version 1 notes already given in this process: one per file per session.
static NOTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Reads, trust-filters and merges every settings file and the `session` pairs; a broken file is the error.
pub fn load_with_session(
    home: &TeffHome,
    project: &ProjectRef,
    library: &Library,
    launch: &Path,
    session: &[(String, String)],
) -> Result<(Settings, Sources)> {
    let trust = trust_state(library, project)?;
    let filter = matches!(trust, TrustState::NeedsApproval { .. });
    let mut resolved = layers::resolve(home, &project.root, session, layers::builtin_registry(), filter)?;
    let mut origins = resolved.origins();
    let mut warnings = resolved.layered.warnings.clone();
    let notes: Vec<String> = {
        let mut seen = NOTED.lock().unwrap_or_else(|p| p.into_inner());
        resolved
            .layered
            .notes
            .iter()
            .filter(|n| seen.insert((*n).clone()))
            .cloned()
            .collect()
    };
    if let TrustState::NeedsApproval { summary } = &trust {
        warnings.push(format!(
            "project .teff/ adds hooks, checks, permissions or MCP servers that are not approved \
             ({} item(s)); they are ignored until approved",
            summary.len()
        ));
    }

    let mut sources = resolved.sources;
    if let Some(message) = compact_order(&resolved.config) {
        let default = to_json(&Context::default());
        for key in ["compact_at", "compact_hard"] {
            let path = format!("context.{key}");
            merge::set_path(&mut resolved.config, &path, default[key].clone());
            sources.remove(&path);
            origins.remove(&path);
        }
        warnings.push(format!("{message}; both are ignored and the defaults apply"));
    }
    let mut config: Config = from_merged(resolved.config)?;
    let mut workflow: Workflow = from_merged(workflow::to_typed(&resolved.workflow))?;

    // subagents.max: config.toml, then the global workflow, then the local one; last set wins.
    if let Some(src) = sources.get("workflow.subagents.max").cloned() {
        config.subagents.max = workflow.subagents.max;
        sources.insert("subagents.max".into(), src);
    } else {
        workflow.subagents.max = config.subagents.max;
        if let Some(src) = sources.get("subagents.max").cloned() {
            sources.insert("workflow.subagents.max".into(), src);
        }
    }

    let instructions = find_instructions(home.root(), launch, &project.root)?;
    let mut settings = Settings {
        config,
        workflow,
        instructions,
        trust,
        warnings,
    };
    let agent_trust = crate::agents::trust::state(library, project)?;
    apply_agent_files(&mut settings, crate::agents::layers::load_all(home.root(), &project.root, &agent_trust));
    let agent_warnings = crate::agents::check(&settings);
    settings.warnings.extend(agent_warnings);
    Ok((settings, Sources { files: sources, origins, notes }))
}

/// Writes each file def into `agent_defs`; a file replaces a table of its name, an unapproved one only adds to it.
fn apply_agent_files(settings: &mut Settings, loaded: crate::agents::layers::LoadedAgents) {
    settings.warnings.extend(loaded.warnings);
    for (name, def) in loaded.defs {
        let Value::Object(mut fields) = to_json(&def) else { continue };
        fields.retain(|_, value| !value.is_null());
        match settings.workflow.agent_defs.get_mut(&name) {
            Some(Value::Object(table)) if loaded.unapproved.contains(&name) => {
                if let Some(base) = table.get("base").cloned() {
                    fields.insert("base".into(), base);
                }
                table.extend(fields);
                settings.warnings.push(format!(
                    "agents.{name}: the project file only adds to the [agents.{name}] table until approved; run `teff agents trust`"
                ));
            }
            Some(table) => {
                *table = Value::Object(fields);
                settings.warnings.push(format!("agents.{name}: the [agents.{name}] table is ignored; the agent file replaces it"));
            }
            None => {
                settings.workflow.agent_defs.insert(name, Value::Object(fields));
            }
        }
    }
}

/// The message when the merged `context.compact_hard` is below `context.compact_at`; an unset key counts as its default.
fn compact_order(config: &Value) -> Option<String> {
    let default = Context::default();
    let share = |key: &str, other: f64| merge::get_path(config, key).and_then(Value::as_f64).unwrap_or(other);
    let at = share("context.compact_at", default.compact_at);
    let hard = share("context.compact_hard", default.compact_hard);
    (hard < at).then(|| format!("context.compact_hard ({hard}) must not be below context.compact_at ({at})"))
}

fn from_merged<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| ConfigError::Invalid {
        path: PathBuf::from("merged settings"),
        message: e.to_string(),
    })
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io("read", path)(e)),
    }
}
