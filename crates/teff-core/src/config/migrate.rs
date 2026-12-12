//! `workflow.json` version 1 to `workflow.toml` version 2 (`teff config migrate`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::layers::{self, builtin_registry, json_to_toml};
use super::merge::normalise_path;
use super::schema::presets::DEFAULT_PRESET;
use super::workflow::{self, LayerFile};
use super::{ConfigError, Result, Workflow, io, read_optional};

const HEADER: &str = "# Converted from workflow.json by `teff config migrate`.\n";

/// The converted file and what the conversion left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    pub toml: String,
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

/// The typed workflow of a v2-named value; `output_style` is not migrated, so it is reset.
fn typed(path: &Path, v2: &Value) -> Result<Workflow> {
    let mut w: Workflow = serde_json::from_value(workflow::to_typed(v2)).map_err(|e| invalid(path, e.to_string()))?;
    w.output_style = Workflow::default().output_style;
    Ok(w)
}

// [SOT:cfg:migrate] Version 1 JSON to version 2 TOML, read back and checked against the JSON.
pub fn convert(path: &Path, json_text: &str) -> Result<Converted> {
    let parsed = workflow::parse(path, json_text)?;
    let mut notes = Vec::new();
    for key in &parsed.unknown {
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
    let original = LayerFile::from_json(parsed);
    let mut value = original.value.clone();
    if let Some(root) = value.as_object_mut() {
        root.shift_remove("version");
        if root.shift_remove("output_style").is_some() {
            notes.push("output_style was dropped; nothing reads it".into());
        }
    }
    let table = json_to_toml(&value)
        .and_then(|v| v.try_into::<toml::Table>().ok())
        .ok_or_else(|| invalid(path, "the workflow does not convert to TOML"))?;
    let body = toml::to_string(&table).map_err(|e| invalid(path, e.to_string()))?;
    let toml = format!("{HEADER}version = 2\npreset = \"{DEFAULT_PRESET}\"\n\n{body}");
    verify(path, &original.value, &toml)?;
    Ok(Converted { toml, notes })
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
    let converted = convert(&json, &json_text)?;
    Ok(Plan { backup: normalise_path(&dir.join("workflow.json.bak")), json, toml, converted, json_text })
}

/// Writes `workflow.toml`, checks it against the JSON, then renames the JSON to `workflow.json.bak`.
pub fn write(plan: &Plan) -> Result<()> {
    if plan.backup.exists() {
        return Err(invalid(&plan.backup, "workflow.json.bak already exists; move it away to migrate"));
    }
    let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&plan.toml);
    let mut file = created.map_err(io("create", &plan.toml))?;
    let checked = std::io::Write::write_all(&mut file, plan.converted.toml.as_bytes())
        .map_err(io("write", &plan.toml))
        .and_then(|()| {
            let written = read_optional(&plan.toml)?.unwrap_or_default();
            let parsed = workflow::parse(&plan.json, &plan.json_text)?;
            verify(&plan.toml, &LayerFile::from_json(parsed).value, &written)
        });
    drop(file);
    if let Err(e) = checked {
        let _ = std::fs::remove_file(&plan.toml);
        return Err(e);
    }
    std::fs::rename(&plan.json, &plan.backup).map_err(io("rename", &plan.json))
}
