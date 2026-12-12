//! Project trust (plan section 6, last bullet): the parts of `.teff/` that can run commands or
//! raise permissions are hashed, shown once and pinned. A change asks again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};
use teff_store::{Library, ProjectRef};

use crate::contract::DeviationPolicy;

use super::Result;
use super::layers::{looser, registry_find};
use super::merge::{flatten, get_path};
use super::rules::ValueKind;
use super::schema::{Registry, Strict};
use super::workflow::collect_spans;
use super::workflow_file::{self, FileOrigin, WorkflowFile};

/// The pin's file name in the library.
pub const TRUST_PIN: &str = "project-trust";

/// Keys of `.teff/config.toml` in the trusted surface.
pub(crate) const CONFIG_SURFACE: [&str; 3] = ["hooks", "mcp", "permissions"];
/// Keys of `.teff/workflow.json` in the trusted surface.
pub(crate) const WORKFLOW_SURFACE: [&str; 2] = ["checks", "mcp"];

/// Tables of `.teff/workflow.toml` in the trusted surface.
pub(crate) const WORKFLOW_SURFACE_V2: [&str; 5] = ["checks", "mcp", "repo", "ci", "stage"];
/// Fields of `agents.<name>` in the trusted surface: what an agent may run, reach and write, and the file it takes as a prompt.
pub(crate) const AGENT_SURFACE: [&str; 6] = ["tools", "exec", "network", "write", "mcp", "prompt"];
/// Trusted in a `workflow.toml` table only: an unapproved agent file may still set its return shape and switches.
const AGENT_TABLE_SURFACE: [&str; 4] = ["prompt_text", "returns", "slash", "spawnable"];

/// Every trusted field of an `agents.<name>` table.
fn table_surface() -> impl Iterator<Item = &'static str> {
    AGENT_SURFACE.into_iter().chain(AGENT_TABLE_SURFACE)
}

/// Whether a dotted settings key (`hooks.x`, `workflow.checks`) lies in the trusted surface:
/// a change to it needs the user's approval on the next load.
pub fn is_trusted_surface(key: &str) -> bool {
    let mut parts = key.split('.');
    match parts.next() {
        Some("workflow") => match parts.next() {
            Some("agents") => parts.nth(1).is_some_and(|f| table_surface().any(|s| s == f)),
            Some(k) => WORKFLOW_SURFACE_V2.contains(&k),
            None => false,
        },
        Some("judge") => parts.next() == Some("consent"),
        Some(first) => CONFIG_SURFACE.contains(&first),
        None => false,
    }
}

/// Removes the trusted surface and the registry's trust keys from a project `workflow.toml` layer.
pub(crate) fn filter_workflow_v2(value: &mut Value, registry: &Registry) {
    super::merge::remove_keys(value, &WORKFLOW_SURFACE_V2);
    // Project vars feed the templates of trusted keys, so they wait for approval too.
    super::merge::remove_keys(value, &["vars"]);
    for field in table_surface() {
        super::merge::remove_pattern(value, &["agents", "*", field]);
    }
    filter_registry(value, registry, "workflow.");
}

/// Removes the trusted surface from a preset the project named: its `config.toml` and workflow tables.
pub(crate) fn filter_preset(config: &mut Value, workflow: &mut Value, registry: &Registry) {
    super::merge::remove_keys(config, &CONFIG_SURFACE);
    filter_registry(config, registry, "");
    filter_workflow_v2(workflow, registry);
}

/// Removes the keys of `registry` flagged `trust`; `prefix` selects the file (`workflow.` or none).
pub(crate) fn filter_registry(value: &mut Value, registry: &Registry, prefix: &str) {
    for key in registry.all().iter().filter(|k| k.trust) {
        let in_workflow = key.path.starts_with("workflow.");
        let rel = match (prefix.is_empty(), in_workflow) {
            (true, false) => key.path,
            (false, true) => &key.path["workflow.".len()..],
            _ => continue,
        };
        let segs: Vec<&str> = rel.split('.').collect();
        super::merge::remove_pattern(value, &segs);
    }
}

// [SOT:workflow:weaken] Drops from unapproved project workflow files what is looser than the value below, one warning each.
pub(crate) fn filter_weakening(
    files: &mut [WorkflowFile],
    global: Option<&Value>,
    builtin: (&Value, &Value),
    registry: &Registry,
    warnings: &mut Vec<String>,
) {
    for i in 0..files.len() {
        if files[i].origin != FileOrigin::Project {
            continue;
        }
        let lower = workflow_file::merged(&files[..i]);
        let file = &mut files[i];
        let text = std::fs::read_to_string(&file.path).unwrap_or_default();
        let spans = toml_edit::Document::parse(text.as_str()).map(|doc| collect_spans(&doc, &text)).unwrap_or_default();
        for (table, lower, base, prefix, span_prefix) in [
            (&mut file.workflow, lower.workflow, builtin.1, "workflow.", ""),
            (&mut file.config, lower.config, builtin.0, "", "config."),
        ] {
            let below = serde_json::to_value(lower).unwrap_or_default();
            let under = |key: &str| [&below, base].into_iter().find_map(|v| get_path(v, key).filter(|v| !v.is_null()));
            let own = serde_json::to_value(&*table).unwrap_or_default();
            for (key, now) in flatten(&own, "") {
                let Some(def) = registry_find(registry, &format!("{prefix}{key}")) else { continue };
                let field = key.strip_prefix("agents.").and_then(|r| r.split_once('.')).and_then(|(_, f)| f.strip_prefix("deviation."));
                let strict = def.strict;
                // A text key is not lockable; the same rows as a `[policy].lock` entry.
                if !(matches!(strict, Strict::Subset | Strict::Superset) || (strict != Strict::None && !matches!(def.kind.0, ValueKind::Text))) {
                    continue;
                }
                // An unset per-agent deviation key inherits the orchestrator's, else the built-in policy.
                let inherited = field.and_then(|f| {
                    let main = format!("agents.orchestrator.deviation.{f}");
                    let set = global.and_then(|g| get_path(g, &main)).or_else(|| under(&main)).cloned();
                    set.or_else(|| super::to_json(&DeviationPolicy::default()).get(f).cloned())
                });
                let locked = under(&key)
                    .cloned()
                    .or(inherited)
                    .or_else(|| def.default.as_ref().and_then(|d| serde_json::to_value(d).ok()));
                let Some(locked) = locked else { continue };
                if matches!(looser(strict, &locked, &now), Ok(false)) {
                    continue;
                }
                remove_leaf(table, &key);
                let line = spans.get(&format!("{span_prefix}{key}")).map_or(1, |s| s.line);
                warnings.push(format!(
                    "{}:{line}: {key} = {now} would weaken a blocking rule; ignored until the project is trusted",
                    file.path.display()
                ));
            }
        }
    }
}

/// Removes the dotted `key` and every table it leaves empty.
fn remove_leaf(table: &mut toml::Table, key: &str) {
    let Some((head, rest)) = key.split_once('.') else {
        table.remove(key);
        return;
    };
    let Some(toml::Value::Table(inner)) = table.get_mut(head) else { return };
    remove_leaf(inner, rest);
    if inner.is_empty() {
        table.remove(head);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustState {
    /// The project adds nothing that needs approval.
    NotNeeded,
    /// The current surface matches the pinned hash.
    Trusted,
    /// Not approved, or changed since; one line per item.
    NeedsApproval { summary: Vec<String> },
}

/// SHA-256 over the canonical trusted surface, `None` when it is empty.
pub fn trust_hash(project_root: &Path) -> Option<String> {
    let surface = Surface::read(project_root);
    if surface.entries.is_empty() {
        return None;
    }
    let mut h = Sha256::new();
    for (name, bytes) in &surface.entries {
        h.update(name.as_bytes());
        h.update([0]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    Some(
        h.finalize()
            .iter()
            .fold(String::with_capacity(64), |mut s, b| {
                let _ = write!(s, "{b:02x}");
                s
            }),
    )
}

/// Compares the current surface with the pin.
pub fn trust_state(library: &Library, project: &ProjectRef) -> Result<TrustState> {
    let Some(hash) = trust_hash(&project.root) else {
        return Ok(TrustState::NotNeeded);
    };
    if library.pinned(&project.id, TRUST_PIN)?.as_deref() == Some(hash.as_str()) {
        return Ok(TrustState::Trusted);
    }
    Ok(TrustState::NeedsApproval {
        summary: Surface::read(&project.root).summary,
    })
}

/// Pins `hash` as approved for the project, registering the project first.
pub fn approve(library: &Library, project: &ProjectRef, hash: &str) -> Result<()> {
    library.touch(project)?;
    library.pin(&project.id, TRUST_PIN, hash)?;
    Ok(())
}

/// Canonical entries keyed by name (sorted), and the readable summary.
struct Surface {
    entries: BTreeMap<String, Vec<u8>>,
    summary: Vec<String>,
}

impl Surface {
    fn read(root: &Path) -> Self {
        let mut s = Self {
            entries: BTreeMap::new(),
            summary: Vec::new(),
        };
        let dir = root.join(".teff");

        let name = ".teff/config.toml";
        if let Ok(bytes) = std::fs::read(dir.join("config.toml")) {
            let parsed = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|t| toml::from_str::<toml::Table>(t).ok())
                .and_then(|t| serde_json::to_value(t).ok());
            match parsed {
                Some(v) => {
                    s.keys(name, &v, &CONFIG_SURFACE);
                    s.consent_grants(name, &v);
                }
                None => s.raw(name, bytes),
            }
        }
        let name = ".teff/workflow.json";
        if let Ok(bytes) = std::fs::read(dir.join("workflow.json")) {
            match serde_json::from_slice::<Value>(&bytes) {
                Ok(v) if v.is_object() => s.keys(name, &v, &WORKFLOW_SURFACE),
                _ => s.raw(name, bytes),
            }
        }
        let name = ".teff/workflow.toml";
        if let Ok(bytes) = std::fs::read(dir.join("workflow.toml")) {
            let parsed = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|t| toml::from_str::<toml::Table>(t).ok())
                .and_then(|t| serde_json::to_value(t).ok());
            match parsed {
                Some(v) => {
                    s.keys(name, &v, &WORKFLOW_SURFACE_V2);
                    // `[merge]` is not a settings key but it rewrites lower layers' lists, so it is hashed too.
                    s.keys(name, &v, &["merge"]);
                    s.keys(name, &v, &["vars"]);
                    s.agent_fields(name, &v);
                    s.preset(name, &v);
                }
                None => s.raw(name, bytes),
            }
        }
        if let Ok(bytes) = std::fs::read(dir.join("mcp.json")) {
            s.summary.push("mcp servers file .teff/mcp.json".into());
            s.entries.insert(".teff/mcp.json".into(), bytes);
        }
        if let Ok(read) = std::fs::read_dir(dir.join("workflows")) {
            let mut named: Vec<(String, std::path::PathBuf)> = read
                .flatten()
                .filter(|e| e.path().is_file() && e.path().extension().is_some_and(|x| x == "toml"))
                .map(|e| (format!(".teff/workflows/{}", e.file_name().to_string_lossy()), e.path()))
                .collect();
            named.sort();
            for (rel, path) in named {
                if let Ok(bytes) = std::fs::read(&path) {
                    s.summary.push(format!("workflow file {rel}"));
                    s.entries.insert(rel, bytes);
                }
            }
        }
        let mut files = Vec::new();
        collect_files(&dir.join("hooks"), ".teff/hooks", &mut files);
        files.sort();
        for (rel, path) in files {
            if let Ok(bytes) = std::fs::read(&path) {
                s.summary.push(format!("hook script {rel}"));
                s.entries.insert(rel, bytes);
            }
        }
        s
    }

    /// An unreadable file is trusted as a whole, byte for byte.
    fn raw(&mut self, name: &str, bytes: Vec<u8>) {
        self.summary.push(format!("unparsed file {name}"));
        self.entries.insert(name.to_string(), bytes);
    }

    fn keys(&mut self, name: &str, v: &Value, keys: &[&str]) {
        for key in keys {
            let Some(item) = v.get(*key) else { continue };
            self.entries
                .insert(format!("{name}#{key}"), canonical(item).into_bytes());
            self.describe(key, item);
        }
    }

    /// The sources `[judge.consent]` agrees to; a `false` only lowers, so it needs no approval.
    fn consent_grants(&mut self, name: &str, v: &Value) {
        for (source, agreed) in v.get("judge").and_then(|j| j.get("consent")).and_then(Value::as_object).into_iter().flatten() {
            if agreed.as_bool() != Some(true) {
                continue;
            }
            self.entries.insert(format!("{name}#judge.consent.{source}"), b"true".to_vec());
            self.summary.push(format!("judge consent {source}: cards may leave this machine"));
        }
    }

    /// A preset the file names that sets trusted keys: approving the file approves that preset's content.
    fn preset(&mut self, name: &str, v: &Value) {
        let Some(preset) = v.get("preset").and_then(Value::as_str) else { return };
        let Ok(shipped) = super::schema::presets::load(preset) else { return };
        let Ok((cfg, wf)) = super::layers::preset_tables(&shipped) else { return };
        let (mut kept_cfg, mut kept_wf) = (cfg.clone(), wf.clone());
        filter_preset(&mut kept_cfg, &mut kept_wf, super::layers::builtin_registry());
        // A trusted key set to the value it already has changes nothing, so it needs no approval.
        if super::layers::preset_effect(&kept_cfg, &kept_wf) == super::layers::preset_effect(&cfg, &wf) {
            return;
        }
        let both = Value::Array(vec![cfg, wf]);
        self.entries
            .insert(format!("{name}#preset"), format!("{preset}:{}", canonical(&both)).into_bytes());
        self.summary.push(format!("preset {preset} sets hooks, checks, permissions or MCP keys"));
    }

    /// The surface fields of every `agents.<name>` table of a version 2 file.
    fn agent_fields(&mut self, name: &str, v: &Value) {
        for (agent, table) in v.get("agents").and_then(Value::as_object).into_iter().flatten() {
            for field in table_surface() {
                let Some(item) = table.get(field) else { continue };
                self.entries
                    .insert(format!("{name}#agents.{agent}.{field}"), canonical(item).into_bytes());
                self.summary.push(format!("agent {agent} {field}: {}", text(Some(item))));
            }
        }
    }

    fn describe(&mut self, key: &str, item: &Value) {
        let lines = &mut self.summary;
        match key {
            // `[merge]` directives rewrite lower layers' lists, so they need approval.
            "merge" => {
                for (k, v) in item.as_object().into_iter().flatten() {
                    lines.push(format!("merge {k}: {}", text(Some(v))));
                }
            }
            "repo" | "ci" => {
                for (k, v) in item.as_object().into_iter().flatten() {
                    lines.push(format!("{key} {k}: {}", text(Some(v))));
                }
            }
            "hooks" => {
                for h in item.as_array().into_iter().flatten() {
                    lines.push(format!(
                        "hook {} {} -> {}",
                        text(h.get("event")),
                        h.get("match").map_or("*".into(), |m| text(Some(m))),
                        text(h.get("run"))
                    ));
                }
            }
            "permissions" => {
                for (k, v) in item.as_object().into_iter().flatten() {
                    // Refused values (like permission mode yolo) are left out of the approval summary.
                    if k == "mode" && v.as_str() == Some("yolo") {
                        continue;
                    }
                    match v.as_array() {
                        Some(list) => {
                            for rule in list {
                                lines.push(format!("permission {k} {}", text(Some(rule))));
                            }
                        }
                        None => lines.push(format!("permission {k} {}", text(Some(v)))),
                    }
                }
            }
            "checks" => {
                for (k, v) in item.as_object().into_iter().flatten() {
                    lines.push(format!("check {k}: {}", text(Some(v))));
                }
            }
            "vars" => {
                for (k, v) in item.as_object().into_iter().flatten() {
                    lines.push(format!("var {k}: {}", text(Some(v))));
                }
            }
            // `mcp` in config.toml holds `servers`; in workflow.json, role -> server names.
            _ => {
                let servers = item.get("servers").and_then(Value::as_object);
                if let Some(servers) = servers {
                    for name in servers.keys() {
                        lines.push(format!("mcp server {name}"));
                    }
                }
                for (k, v) in item.as_object().into_iter().flatten() {
                    if k != "servers" || servers.is_none() {
                        lines.push(format!("mcp role {k}: {}", text(Some(v))));
                    }
                }
            }
        }
    }
}

/// Strings bare, everything else as compact JSON.
fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| text(Some(x)))
            .collect::<Vec<_>>()
            .join(", "),
        Some(other) => other.to_string(),
        None => "?".into(),
    }
}

/// JSON with object keys sorted at every level.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let body: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&m[k])))
                .collect();
            format!("{{{}}}", body.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// Every file below `dir` as (`/`-separated path relative to the project, absolute path).
fn collect_files(dir: &Path, rel: &str, out: &mut Vec<(String, std::path::PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{rel}/{name}");
        match entry.file_type() {
            Ok(t) if t.is_dir() => collect_files(&entry.path(), &rel, out),
            Ok(_) => out.push((rel, entry.path())),
            Err(_) => {}
        }
    }
}
