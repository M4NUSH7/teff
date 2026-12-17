//! Prompt-caching settings (ADR 0007 section 5): the project then the global `config.toml` per
//! key, then a built-in default per agent type. `/cache` shows where each value comes from.

use std::path::{Path, PathBuf};

use serde_json::Value;
use teff_provider::CacheTtl;

use super::merge::normalise_path;
use super::rules;
use super::schema::stops::duration_text;
use super::{CacheSettings, ConfigError, ProjectRef, Result, Role, Target, TeffHome, config, io, read_optional};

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

/// `5m`, `1h` or `36m`, as the files spell it.
pub fn ttl_str(ttl: CacheTtl) -> String {
    match ttl {
        CacheTtl::FiveMinutes => "5m".into(),
        CacheTtl::OneHour => "1h".into(),
        CacheTtl::Other(secs) => duration_text(u64::from(secs) * 1000),
    }
}

fn parse_ttl(s: &str) -> Option<CacheTtl> {
    rules::check("cache.ttl", &Value::String(s.into())).ok()?;
    match rules::duration_ms(s)? / 1000 {
        300 => Some(CacheTtl::FiveMinutes),
        3600 => Some(CacheTtl::OneHour),
        secs => u32::try_from(secs).ok().map(CacheTtl::Other),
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

/// The `cache` keys of the two files, as written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CacheLayers {
    pub project: CacheSettings,
    pub global: CacheSettings,
}

/// Reads `cache` from the global and project `config.toml`; a missing file sets nothing, a broken one is the error.
pub fn layers(home: &TeffHome, root: &Path) -> Result<CacheLayers> {
    let toml = |path: PathBuf| -> Result<CacheSettings> {
        let path = normalise_path(&path);
        let Some(text) = read_optional(&path)? else { return Ok(CacheSettings::default()) };
        let parsed = config::parse(&path, &text)?;
        typed(&path, parsed.value.get("cache"))
    };
    Ok(CacheLayers {
        project: toml(root.join(".teff").join("config.toml"))?,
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
    resolve_levels(&file_levels(layers), CachePolicy::builtin(role))
}

/// The `default` row: the `config.toml` files over [`CachePolicy::DEFAULT`].
pub fn resolve_default(layers: &CacheLayers) -> ResolvedCache {
    resolve_levels(&file_levels(layers), CachePolicy::DEFAULT)
}

fn file_levels(layers: &CacheLayers) -> [(&CacheSettings, CacheSource); 2] {
    [(&layers.project, CacheSource::Project), (&layers.global, CacheSource::Global)]
}

fn resolve_levels(levels: &[(&CacheSettings, CacheSource)], builtin: CachePolicy) -> ResolvedCache {
    fn first<T>(
        levels: &[(&CacheSettings, CacheSource)],
        get: impl Fn(&CacheSettings) -> Option<T>,
        builtin: T,
    ) -> (T, CacheSource) {
        levels
            .iter()
            .find_map(|(s, source)| get(s).map(|v| (v, *source)))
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

/// The policy of `role` from merged settings, the same values as [`resolve`].
pub fn policy(settings: &super::Settings, role: Role) -> CachePolicy {
    resolve_levels(&[(&settings.config.cache, CacheSource::Project)], CachePolicy::builtin(role)).policy
}

/// Removes the `[cache]` table from the `config.toml` of `target`. `Ok(None)` when that file has none.
pub fn clear(home: &TeffHome, project: &ProjectRef, target: Target) -> Result<Option<PathBuf>> {
    let dir = match target {
        Target::Global => home.root().to_path_buf(),
        Target::Project => project.root.join(".teff"),
    };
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
    std::fs::write(&path, out).map_err(io("write", &path))?;
    Ok(Some(path))
}
