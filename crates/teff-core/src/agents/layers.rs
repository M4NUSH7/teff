//! Agent files in three layers (bundled, global, project) with the trust pin applied to a project file's widening keys.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::files::{self, AgentFile, AgentFileError, AgentScope};
use super::{AgentDef, bundled, trust as pin};
use crate::config::{AGENT_SURFACE, TrustState, to_json};

/// The merged defs by name, and one line per problem or ignored key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedAgents {
    pub defs: BTreeMap<String, AgentDef>,
    pub warnings: Vec<String>,
    /// Names that only unapproved project files define.
    pub unapproved: BTreeSet<String>,
    /// The user's file behind each name; a locked file counts only when no lower layer defines the name.
    pub origins: BTreeMap<String, PathBuf>,
}

/// Whether an agent file key can widen what the agent does: the table surface, `prompt_file` and `read`.
fn widens(key: &str) -> bool {
    AGENT_SURFACE.contains(&key) || matches!(key, "prompt_file" | "read")
}

fn shipped() -> (Vec<AgentFile>, Vec<AgentFileError>) {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    for (name, text) in bundled::files() {
        match files::parse_file(Path::new(name), text, AgentScope::Bundled) {
            Ok(file) => found.push(file),
            Err(e) => errors.push(e),
        }
    }
    (found, errors)
}

/// The project layer parsed from the bytes the pin is checked against; no file is read again.
fn project_layer(dir: &Path, read: &pin::Files) -> (Vec<AgentFile>, Vec<AgentFileError>) {
    let mut found = Vec::new();
    let mut errors = Vec::new();
    for (name, bytes) in read {
        let path = dir.join(name);
        let parsed = match bytes.as_deref().map(std::str::from_utf8) {
            Some(Ok(text)) => files::parse_file(&path, text, AgentScope::Project),
            _ => Err(AgentFileError { path, line: None, message: "cannot read the file".into() }),
        };
        match parsed {
            Ok(file) => found.push(file),
            Err(e) => errors.push(e),
        }
    }
    (found, errors)
}

/// The keys the file writes: the parser fills defaults, so the def alone does not tell them.
fn written_keys(file: &AgentFile, project: &pin::Files) -> Option<toml::Table> {
    let text = match file.scope {
        AgentScope::Bundled => bundled::files().into_iter().find(|(name, _)| file.path == Path::new(name))?.1.to_string(),
        AgentScope::Global => std::fs::read_to_string(&file.path).ok()?,
        AgentScope::Project => String::from_utf8(project.get(file.path.file_name()?.to_str()?)?.clone()?).ok()?,
    };
    toml::from_str(&text).ok()
}

// [SOT:agents:layers] The one load path of agent files: layer order, replace-by-key, the pin filter.
pub fn load_all(home_root: &Path, project_root: &Path, trust: &TrustState) -> LoadedAgents {
    let mut out = LoadedAgents::default();
    let mut merged: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let dir = pin::project_dir(project_root);
    // Project files are read once: the bytes checked against the pin are the bytes applied.
    let project = pin::read(project_root).unwrap_or_else(|e| {
        if e.kind() != std::io::ErrorKind::NotFound {
            out.warnings.push(format!("{}: cannot read the folder: {e}", dir.display()));
        }
        pin::Files::new()
    });
    let pinned = *trust == TrustState::Trusted && (project.is_empty() || pin::covers(home_root, project_root, &project));
    let layers = [
        shipped(),
        files::load_dir(&home_root.join("agents"), AgentScope::Global),
        project_layer(&dir, &project),
    ];
    for (found, errors) in layers {
        out.warnings.extend(errors.iter().chain(&files::check_unique(&found)).map(ToString::to_string));
        let mut seen = BTreeSet::new();
        let twice: BTreeSet<&str> = found.iter().map(|f| f.name.as_str()).filter(|n| !seen.insert(*n)).collect();
        for file in found.iter().filter(|f| !twice.contains(f.name.as_str())) {
            let Some(keys) = written_keys(file, &project) else {
                out.warnings.push(format!("{}: changed while loading; skipped", file.path.display()));
                continue;
            };
            let Value::Object(mut values) = to_json(&file.def) else { continue };
            let locked = file.scope == AgentScope::Project && !pinned;
            let only_locked = locked && !merged.contains_key(&file.name);
            if only_locked {
                out.unapproved.insert(file.name.clone());
            }
            if only_locked || (!locked && file.scope != AgentScope::Bundled) {
                out.origins.insert(file.name.clone(), file.path.clone());
            }
            let entry = merged.entry(file.name.clone()).or_default();
            let mut ignored = Vec::new();
            // A new prefix would move the agent under another ceiling, so it waits for the pin too.
            let base = Value::from(file.base.name());
            if locked && entry.get("base").is_some_and(|lower| *lower != base) {
                ignored.push("prefix");
            } else {
                entry.insert("base".into(), base);
            }
            for key in keys.keys().map(String::as_str) {
                if locked && widens(key) {
                    ignored.push(key);
                    continue;
                }
                // `prompt` and `prompt_file` are one setting: either one replaces both of a lower layer.
                let field = match key {
                    "prompt" => "prompt_text",
                    "prompt_file" => "prompt",
                    other => other,
                };
                if matches!(key, "prompt" | "prompt_file") {
                    entry.remove("prompt");
                    entry.remove("prompt_text");
                }
                if let Some(value) = values.remove(field) {
                    entry.insert(field.to_string(), value);
                }
            }
            if !ignored.is_empty() {
                out.warnings.push(format!(
                    "{}: {} ignored until approved; run `teff agents trust`",
                    file.path.display(),
                    ignored.join(", ")
                ));
            }
        }
    }
    for (name, fields) in merged {
        match serde_json::from_value(Value::Object(fields)) {
            Ok(def) => {
                out.defs.insert(name, def);
            }
            Err(e) => out.warnings.push(format!("agents.{name}: {e}")),
        }
    }
    out
}
