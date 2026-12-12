//! `workflow.json` version 1 to `workflow.toml` version 2 (`teff config migrate`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::layers::{self, builtin_registry, json_to_toml};
use super::merge::{self, normalise_path};
use super::schema::presets::DEFAULT_PRESET;
use super::workflow::{self, LayerFile};
use super::{ConfigError, Result, Workflow, io, read_optional, removed};

const HEADER: &str = "# Converted from workflow.json by `teff config migrate`.\n";

/// The converted file and what the conversion left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    pub toml: String,
    /// The new `config.toml` text when a removed key of the JSON moved there.
    pub config: Option<String>,
    pub notes: Vec<String>,
}

/// What `teff config migrate` would do in one folder.
#[derive(Debug, Clone)]
pub struct Plan {
    pub json: PathBuf,
    pub toml: PathBuf,
    pub backup: PathBuf,
    pub converted: Converted,
    json_text: String,
}

fn invalid(path: &Path, message: impl Into<String>) -> ConfigError {
    ConfigError::Invalid { path: normalise_path(path), message: message.into() }
}

/// The typed workflow of a v2-named value.
fn typed(path: &Path, v2: &Value) -> Result<Workflow> {
    serde_json::from_value(workflow::to_typed(v2)).map_err(|e| invalid(path, e.to_string()))
}

/// The removed keys a v1 value holds, as an object of their own; the `hooks` list keeps its own note.
fn removed_part(value: &Value, prefix: &str) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (k, v) in value.as_object().into_iter().flatten() {
        let path = merge::join(prefix, k);
        if removed::find(&path).is_some() {
            out.insert(k.clone(), v.clone());
        } else {
            let inner = removed_part(v, &path);
            if !inner.is_empty() {
                out.insert(k.clone(), Value::Object(inner));
            }
        }
    }
    out
}

/// Moves or drops the removed keys of `old` against `config_text`; the new config text when one moved.
fn replace_removed(path: &Path, old: &Value, config_text: &str, notes: &mut Vec<String>) -> Result<Option<String>> {
    let table = json_to_toml(old)
        .and_then(|v| v.try_into::<toml::Table>().ok())
        .ok_or_else(|| invalid(path, "the workflow does not convert to TOML"))?;
    let text = toml::to_string(&table).map_err(|e| invalid(path, e.to_string()))?;
    let out = removed::rewrite(&text, config_text).map_err(|e| invalid(path, e))?;
    notes.extend(out.moved.iter().map(|m| format!("moved {} to {} in config.toml", m.from, m.to)));
    notes.extend(out.kept.iter().map(|m| format!("{} was not carried over: {} already has a value", m.from, m.to)));
    notes.extend(out.dropped.iter().map(|d| format!("{} was not carried over: {}", d.key, d.note)));
    Ok((!out.moved.is_empty()).then_some(out.config))
}

// [SOT:cfg:migrate] Version 1 JSON to version 2 TOML, read back and checked against the JSON.
pub fn convert(path: &Path, json_text: &str) -> Result<Converted> {
    convert_into(path, json_text, "")
}

/// [`convert`], with the `config.toml` beside the JSON that removed keys move into.
fn convert_into(path: &Path, json_text: &str, config_text: &str) -> Result<Converted> {
    let parsed = workflow::parse(path, json_text)?;
    let raw: Value = serde_json::from_str(json_text).map_err(|e| invalid(path, e.to_string()))?;
    let old = Value::Object(removed_part(&raw, "workflow"));
    let mut notes = Vec::new();
    // A removed key is unknown to the loader and reported by `replace_removed` instead.
    for key in parsed.unknown.iter().filter(|k| merge::get_path(&old, k).is_none()) {
        if key == "hooks" {
            let n = hooks_count(json_text);
            notes.push(format!("hooks was not carried over: hooks are read from config.toml now; move these {n} entries there as [[hooks]] tables"));
        } else {
            notes.push(format!("unknown key {key} was not carried over"));
        }
    }
    for (key, message) in &parsed.refused {
        notes.push(format!("{key} was not carried over ({message}); the default applies"));
    }
    let config = match old.as_object() {
        Some(found) if !found.is_empty() => replace_removed(path, &old, config_text, &mut notes)?,
        _ => None,
    };
    let original = LayerFile::from_json(parsed);
    let mut value = original.value.clone();
    if let Some(root) = value.as_object_mut() {
        root.shift_remove("version");
    }
    let table = json_to_toml(&value)
        .and_then(|v| v.try_into::<toml::Table>().ok())
        .ok_or_else(|| invalid(path, "the workflow does not convert to TOML"))?;
    let body = toml::to_string(&table).map_err(|e| invalid(path, e.to_string()))?;
    let toml = format!("{HEADER}version = 2\npreset = \"{DEFAULT_PRESET}\"\n\n{body}");
    verify(path, &original.value, &toml)?;
    Ok(Converted { toml, config, notes })
}

/// How many entries the v1 file's `hooks` array holds.
fn hooks_count(json_text: &str) -> usize {
    serde_json::from_str::<Value>(json_text).ok().and_then(|v| v.get("hooks").and_then(Value::as_array).map(Vec::len)).unwrap_or(0)
}

/// The TOML must read back as the same workflow settings and the default preset.
fn verify(path: &Path, original_v2: &Value, toml_text: &str) -> Result<()> {
    let back = workflow::parse_toml(path, toml_text, builtin_registry())?;
    let same_preset = back.preset.as_ref().is_some_and(|(name, _)| name == DEFAULT_PRESET);
    if !back.parsed.unknown.is_empty() || !same_preset || typed(path, original_v2)? != typed(path, &back.value)? {
        return Err(invalid(path, "the converted file would change the settings; nothing was written"));
    }
    Ok(())
}

/// Reads the `workflow.json` in `dir` and converts it. Nothing is written.
pub fn plan(dir: &Path) -> Result<Plan> {
    let (json, toml) = (normalise_path(&dir.join("workflow.json")), normalise_path(&dir.join("workflow.toml")));
    let Some(json_text) = read_optional(&json)? else {
        return Err(invalid(&json, "there is no workflow.json to migrate"));
    };
    if layers::workflow_path(dir).1 == layers::Format::Toml {
        return Err(invalid(&toml, "workflow.toml already exists; move it away to migrate again"));
    }
    let config_text = read_optional(&normalise_path(&dir.join("config.toml")))?.unwrap_or_default();
    let converted = convert_into(&json, &json_text, &config_text)?;
    Ok(Plan { backup: normalise_path(&dir.join("workflow.json.bak")), json, toml, converted, json_text })
}

/// The `config.toml` of the folder and the name its backup takes.
fn config_paths(plan: &Plan) -> (PathBuf, PathBuf) {
    (plan.toml.with_file_name("config.toml"), plan.toml.with_file_name("config.toml.bak"))
}

/// What `write_config` changed, kept to undo it; `backup` is `None` when there was no `config.toml`.
struct ConfigChange {
    path: PathBuf,
    backup: Option<PathBuf>,
}

impl ConfigChange {
    /// Puts `config.toml` back; a backup that could not be restored stays.
    fn undo(&self) {
        let Some(backup) = &self.backup else {
            let _ = std::fs::remove_file(&self.path);
            return;
        };
        if std::fs::copy(backup, &self.path).is_ok() {
            let _ = std::fs::remove_file(backup);
        }
    }
}

/// Writes `config.toml` with the moved keys, keeping the old file as `config.toml.bak`.
fn write_config(plan: &Plan) -> Result<Option<ConfigChange>> {
    let Some(text) = &plan.converted.config else { return Ok(None) };
    let (path, backup) = config_paths(plan);
    let backup = if path.exists() {
        // A file that cannot be written fails here, before a backup of it exists.
        std::fs::OpenOptions::new().write(true).open(&path).map_err(io("write", &path))?;
        std::fs::copy(&path, &backup).map_err(io("copy", &path))?;
        Some(backup)
    } else {
        None
    };
    let change = ConfigChange { path, backup };
    std::fs::write(&change.path, text).map_err(io("write", &change.path)).inspect_err(|_| change.undo())?;
    Ok(Some(change))
}

/// Writes `workflow.toml`, checks it against the JSON, then renames the JSON to `workflow.json.bak`.
pub fn write(plan: &Plan) -> Result<()> {
    if plan.backup.exists() {
        return Err(invalid(&plan.backup, "workflow.json.bak already exists; move it away to migrate"));
    }
    let (config, config_backup) = config_paths(plan);
    if plan.converted.config.is_some() && config.exists() && config_backup.exists() {
        return Err(invalid(&config_backup, "config.toml.bak already exists; move it away to migrate"));
    }
    let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&plan.toml);
    let mut file = created.map_err(io("create", &plan.toml))?;
    let checked = std::io::Write::write_all(&mut file, plan.converted.toml.as_bytes())
        .map_err(io("write", &plan.toml))
        .and_then(|()| {
            let written = read_optional(&plan.toml)?.unwrap_or_default();
            let parsed = workflow::parse(&plan.json, &plan.json_text)?;
            verify(&plan.toml, &LayerFile::from_json(parsed).value, &written)?;
            write_config(plan)
        });
    drop(file);
    let renamed = checked.and_then(|change| {
        std::fs::rename(&plan.json, &plan.backup).map_err(io("rename", &plan.json)).inspect_err(|_| {
            if let Some(change) = &change {
                change.undo();
            }
        })
    });
    renamed.inspect_err(|_| {
        let _ = std::fs::remove_file(&plan.toml);
    })
}
