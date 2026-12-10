//! Prompt-caching settings per agent type (ADR 0007 section 5): four levels per key, nearest
//! first, then a built-in default per agent type. `/cache` shows where each value comes from.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use teff_provider::CacheTtl;

use super::layers::{Format, builtin_registry, workflow_path};
use super::merge::normalise_path;
use super::{CacheSettings, ConfigError, ProjectRef, Result, Role, Target, TeffHome, config, io, read_optional, workflow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Breakpoints {
    /// Tools, system, the end of the previous turn and the end of the history; at most four.
    Auto,
    Tools,
    ToolsSystem,
    Off,
}

impl Breakpoints {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tools => "tools",
            Self::ToolsSystem => "tools+system",
            Self::Off => "off",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "tools" => Some(Self::Tools),
            "tools+system" => Some(Self::ToolsSystem),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// `5m` or `1h`, as the files spell it.
pub fn ttl_str(ttl: CacheTtl) -> &'static str {
    match ttl {
        CacheTtl::FiveMinutes => "5m",
        CacheTtl::OneHour => "1h",
    }
}

fn parse_ttl(s: &str) -> Option<CacheTtl> {
    match s {
        "5m" => Some(CacheTtl::FiveMinutes),
        "1h" => Some(CacheTtl::OneHour),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachePolicy {
    /// `false` sends no cache marks; the cache-stable layout stays.
    pub enabled: bool,
    pub ttl: CacheTtl,
    pub breakpoints: Breakpoints,
    /// `None`: the provider's minimum (`teff_provider::cache::min_prefix`).
    pub min_prefix_tokens: Option<u64>,
}

impl CachePolicy {
    /// What the `default` level holds when no file sets it: on, `5m`, `auto`, the provider's
    /// minimum.
    pub const DEFAULT: CachePolicy = CachePolicy {
        enabled: true,
        ttl: CacheTtl::FiveMinutes,
        breakpoints: Breakpoints::Auto,
        min_prefix_tokens: None,
    };

    /// The built-in policy of an agent type: the orchestrator's long-lived prefix on the 1-hour
    /// cache, utility calls uncached, everything else on the 5-minute cache.
    pub fn builtin(role: Role) -> CachePolicy {
        match role {
            Role::Orchestrator => CachePolicy {
                ttl: CacheTtl::OneHour,
                ..Self::DEFAULT
            },
            Role::Implementor | Role::Worker | Role::Reviewer => Self::DEFAULT,
            Role::Utility => CachePolicy {
                enabled: false,
                ..Self::DEFAULT
            },
        }
    }
}

/// Where one value of a resolved policy came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheSource {
    /// The agent type in the project `workflow.json`.
    AgentProject,
    /// The agent type in the global `workflow.json`.
    AgentGlobal,
    /// The project `config.toml`.
    Project,
    /// The global `config.toml`.
    Global,
    BuiltIn,
}

impl CacheSource {
    /// As `/cache` prints it.
    pub fn label(self) -> &'static str {
        match self {
            Self::AgentProject => "project",
            Self::AgentGlobal => "global",
            Self::Project => "project config",
            Self::Global => "global config",
            Self::BuiltIn => "built-in",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedCache {
    pub policy: CachePolicy,
    /// Per key: `enabled`, `ttl`, `breakpoints`, `min_prefix_tokens`.
    pub sources: [CacheSource; 4],
}

/// The `cache` keys of the four files, as written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CacheLayers {
    pub agent_project: BTreeMap<String, CacheSettings>,
    pub agent_global: BTreeMap<String, CacheSettings>,
    pub project: CacheSettings,
    pub global: CacheSettings,
}

/// Reads the `cache` keys of the global and project `config.toml` and `workflow.json` under
/// `root`. A missing file sets nothing; a broken one is the error that names it.
pub fn layers(home: &TeffHome, root: &Path) -> Result<CacheLayers> {
    let dir = root.join(".teff");
    let toml = |path: PathBuf| -> Result<CacheSettings> {
        let path = normalise_path(&path);
        let Some(text) = read_optional(&path)? else { return Ok(CacheSettings::default()) };
        let parsed = config::parse(&path, &text)?;
        typed(&path, parsed.value.get("cache"))
    };
    let json = |dir: &Path| -> Result<BTreeMap<String, CacheSettings>> {
        let (path, format) = workflow_path(dir);
        let Some(text) = read_optional(&path)? else { return Ok(BTreeMap::new()) };
        let parsed = match format {
            Format::Json => workflow::parse(&path, &text)?,
            Format::Toml => workflow::parse_toml(&path, &text, builtin_registry())?.parsed,
        };
        typed(&path, parsed.value.get("cache"))
    };
    Ok(CacheLayers {
        agent_project: json(&dir)?,
        agent_global: json(home.root())?,
        project: toml(dir.join("config.toml"))?,
        global: toml(home.config_toml())?,
    })
}

fn typed<T: serde::de::DeserializeOwned + Default>(path: &Path, value: Option<&Value>) -> Result<T> {
    match value {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| ConfigError::Invalid {
            path: path.to_path_buf(),
            message: format!("cache: {e}"),
        }),
    }
}

/// The policy of `role` and the level each of its values came from.
pub fn resolve(layers: &CacheLayers, role: Role) -> ResolvedCache {
    let agent = role.as_str();
    let levels = [
        (layers.agent_project.get(agent), CacheSource::AgentProject),
        (layers.agent_global.get(agent), CacheSource::AgentGlobal),
        (Some(&layers.project), CacheSource::Project),
        (Some(&layers.global), CacheSource::Global),
    ];
    resolve_levels(&levels, CachePolicy::builtin(role))
}

/// The `default` level alone (the `config.toml` files over [`CachePolicy::DEFAULT`]): what an
/// agent type without its own keys and without a built-in difference gets.
pub fn resolve_default(layers: &CacheLayers) -> ResolvedCache {
    let levels = [
        (Some(&layers.project), CacheSource::Project),
        (Some(&layers.global), CacheSource::Global),
    ];
    resolve_levels(&levels, CachePolicy::DEFAULT)
}

fn resolve_levels(levels: &[(Option<&CacheSettings>, CacheSource)], builtin: CachePolicy) -> ResolvedCache {
    fn first<T>(
        levels: &[(Option<&CacheSettings>, CacheSource)],
        get: impl Fn(&CacheSettings) -> Option<T>,
        builtin: T,
    ) -> (T, CacheSource) {
        levels
            .iter()
            .find_map(|(s, source)| s.and_then(&get).map(|v| (v, *source)))
            .unwrap_or((builtin, CacheSource::BuiltIn))
    }
    let (enabled, s0) = first(levels, |s| s.enabled, builtin.enabled);
    let (ttl, s1) = first(levels, |s| s.ttl.as_deref().and_then(parse_ttl), builtin.ttl);
    let (breakpoints, s2) = first(levels, |s| s.breakpoints.as_deref().and_then(Breakpoints::parse), builtin.breakpoints);
    let (min_prefix_tokens, s3) = first(levels, |s| s.min_prefix_tokens.map(Some), builtin.min_prefix_tokens);
    ResolvedCache {
        policy: CachePolicy {
            enabled,
            ttl,
            breakpoints,
            min_prefix_tokens,
        },
        sources: [s0, s1, s2, s3],
    }
}

/// The policy of `role` from merged settings: the same values as [`resolve`], since merging
/// already puts the project file over the global one within each file kind.
pub fn policy(settings: &super::Settings, role: Role) -> CachePolicy {
    let levels = [
        (settings.workflow.cache.get(role.as_str()), CacheSource::AgentProject),
        (Some(&settings.config.cache), CacheSource::Project),
    ];
    resolve_levels(&levels, CachePolicy::builtin(role)).policy
}

/// Removes `cache.<agent>` from the `workflow.json` of `target` (`agent` = `None`: the `[cache]`
/// table from its `config.toml`). `Ok(None)` when that file sets nothing there.
pub fn clear(home: &TeffHome, project: &ProjectRef, agent: Option<&str>, target: Target) -> Result<Option<PathBuf>> {
    let dir = match target {
        Target::Global => home.root().to_path_buf(),
        Target::Project => project.root.join(".teff"),
    };
    let (path, text) = match agent {
        Some(agent) if workflow_path(&dir).1 == Format::Toml => {
            let path = workflow_path(&dir).0;
            let Some(text) = read_optional(&path)? else { return Ok(None) };
            let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
                let at = e.span().map_or(0, |s| s.start);
                super::merge::parse_error(&path, &text, at, e.message())
            })?;
            let Some(cache) = doc.get_mut("cache").and_then(|c| c.as_table_like_mut()) else { return Ok(None) };
            if cache.remove(agent).is_none() {
                return Ok(None);
            }
            let empty = cache.is_empty();
            if empty {
                doc.remove("cache");
            }
            let out = doc.to_string();
            workflow::parse_toml(&path, &out, builtin_registry())?;
            (path, out)
        }
        Some(agent) => {
            let path = workflow_path(&dir).0;
            let Some(text) = read_optional(&path)? else { return Ok(None) };
            let mut root: Value = serde_json::from_str(&text).map_err(|e| ConfigError::Parse {
                path: path.clone(),
                line: e.line(),
                column: e.column(),
                message: e.to_string(),
            })?;
            let Some(Value::Object(cache)) = root.get_mut("cache") else { return Ok(None) };
            if cache.shift_remove(agent).is_none() {
                return Ok(None);
            }
            if cache.is_empty() {
                root.as_object_mut().map(|o| o.shift_remove("cache"));
            }
            let out = serde_json::to_string_pretty(&root).expect("JSON values serialise") + "\n";
            workflow::parse(&path, &out)?;
            (path, out)
        }
        None => {
            let path = normalise_path(&dir.join("config.toml"));
            let Some(text) = read_optional(&path)? else { return Ok(None) };
            let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
                let at = e.span().map_or(0, |s| s.start);
                super::merge::parse_error(&path, &text, at, e.message())
            })?;
            if doc.remove("cache").is_none() {
                return Ok(None);
            }
            let out = doc.to_string();
            config::parse(&path, &out)?;
            (path, out)
        }
    };
    std::fs::write(&path, text).map_err(io("write", &path))?;
    Ok(Some(path))
}
