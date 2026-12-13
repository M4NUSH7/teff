//! Built-in presets: workflow files shipped in the binary, in the format a user writes.

use std::path::PathBuf;

use super::{ConfigFile, Registry};
use crate::agents::AgentDef;
use crate::config::rules;
use crate::config::workflow::{agent_entries, is_def_field};
use crate::config::workflow_file::{self, FileOrigin};

/// The preset in effect when no layer names one.
pub const DEFAULT_PRESET: &str = "classic";

// [SOT:cfg:presets] Built-in presets (S3); later units append the rows for their keys.
const SOURCES: [(&str, &str); 5] = [
    ("classic", include_str!("classic.toml")),
    ("standard", include_str!("standard.toml")),
    ("solo", include_str!("solo.toml")),
    ("strict", include_str!("strict.toml")),
    ("docs", include_str!("docs.toml")),
];

/// One parsed preset; the keys inside each table are written without the file prefix.
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub name: String,
    pub workflow: toml::Table,
    pub config: toml::Table,
}

/// One value a preset sets, with the registry path it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct PresetValue {
    pub file: ConfigFile,
    /// The path in the registry (`workflow.` prefix for workflow.toml keys).
    pub path: String,
    pub value: toml::Value,
}

/// The names of the built-in presets.
pub fn names() -> Vec<&'static str> {
    SOURCES.iter().map(|(n, _)| *n).collect()
}

/// The TOML text of a preset.
pub fn text(name: &str) -> Option<&'static str> {
    SOURCES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t)
}

/// The load note for a preset name that is read as another one: `none` only.
pub fn legacy_note(name: &str) -> Option<&'static str> {
    (name == "none").then_some("preset `none` is now `classic`; change workflow.preset")
}

/// Parses a shipped preset with the workflow file parser; `none` is read as the default.
pub fn load(name: &str) -> Result<Preset, String> {
    let wanted = if legacy_note(name).is_some() { DEFAULT_PRESET } else { name };
    let (name, text) = SOURCES
        .iter()
        .find(|(n, _)| *n == wanted)
        .copied()
        .ok_or_else(|| format!("unknown preset `{name}`"))?;
    let path = PathBuf::from(format!("presets/{name}.toml"));
    let file = workflow_file::parse(name, FileOrigin::Shipped, &path, text).map_err(|problems| {
        let lines: Vec<String> = problems.iter().map(ToString::to_string).collect();
        format!("preset {name}: {}", lines.join("\n"))
    })?;
    Ok(Preset { name: file.name, workflow: file.workflow, config: file.config })
}

/// Every built-in preset, parsed.
pub fn all() -> Result<Vec<Preset>, String> {
    SOURCES.iter().map(|(n, _)| load(n)).collect()
}

impl Preset {
    /// Every value the preset sets, tables flattened; an array is one value.
    pub fn values(&self) -> Vec<PresetValue> {
        let mut out = Vec::new();
        flatten(ConfigFile::Config, "", &self.config, &mut out);
        flatten(ConfigFile::Workflow, "workflow", &self.workflow, &mut out);
        out
    }

    /// The problems with this preset against `registry`: an unknown key, a value its rule refuses, a wrong file.
    pub fn validate(&self, registry: &Registry) -> Vec<String> {
        let mut problems = Vec::new();
        // An array of tables (`[[hooks]]`) with no row of its own is checked field by field.
        let mut values = Vec::new();
        for v in self.values() {
            if let (toml::Value::Array(items), None) = (&v.value, registry.get(&v.path))
                && !items.is_empty()
                && items.iter().all(toml::Value::is_table)
            {
                for item in items.iter().filter_map(toml::Value::as_table) {
                    flatten(v.file, &v.path, item, &mut values);
                }
                continue;
            }
            values.push(v);
        }
        self.check_agent_entries(&mut problems);
        for v in values {
            // `[agents.<name>]` entries have no registry row; `check_agent_entries` covers them.
            if v.file == ConfigFile::Workflow && is_agent_entry(&v.path) {
                continue;
            }
            let Some(key) = registry.get(&v.path) else {
                problems.push(format!("{}: unknown key {}", self.name, v.path));
                continue;
            };
            if key.file != v.file {
                problems.push(format!("{}: {} belongs in {}", self.name, v.path, key.file.name()));
            }
            match serde_json::to_value(&v.value) {
                Ok(json) => {
                    if let Err(message) = rules::check(&v.path, &json) {
                        problems.push(format!("{}: {message}", self.name));
                    }
                }
                Err(e) => problems.push(format!("{}: {}: {e}", self.name, v.path)),
            }
        }
        problems
    }

    /// Reads each agent entry the way `agents::resolve` does at run time.
    fn check_agent_entries(&self, problems: &mut Vec<String>) {
        match serde_json::to_value(&self.workflow) {
            Ok(full) => {
                for (name, entry) in agent_entries(&full) {
                    if let Err(e) = serde_json::from_value::<AgentDef>(entry) {
                        problems.push(format!("{}: agents.{name}: {e}", self.name));
                    }
                }
            }
            Err(e) => problems.push(format!("{}: agents: {e}", self.name)),
        }
    }
}

/// Whether `path` is a field of an agent the preset defines.
pub(crate) fn is_agent_entry(path: &str) -> bool {
    let entry = path.strip_prefix("workflow.agents.").and_then(|rest| rest.split_once('.'));
    entry.is_some_and(|(name, rest)| is_def_field(name, rest.split_once('.').map_or(rest, |(field, _)| field)))
}

fn flatten(file: ConfigFile, prefix: &str, table: &toml::Table, out: &mut Vec<PresetValue>) {
    for (k, v) in table {
        let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            toml::Value::Table(t) => flatten(file, &path, t, out),
            other => out.push(PresetValue { file, path, value: other.clone() }),
        }
    }
}
