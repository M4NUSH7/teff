//! Server definitions (plan section 15, layer 1): `[mcp.servers.<name>]` in the global and
//! project `config.toml`, and `<root>/.teff/mcp.json`, merged by name with the project over
//! the global. A server is off until enabled. Changes are written back to the file a server
//! came from; no secret is ever written by teff.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{McpServer, Settings, TeffHome, ToolDecision, TrustState};
use crate::policy::McpSetting;

/// Which file a server came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerSource {
    Global,
    Project,
    McpJson,
}

impl ServerSource {
    /// The name `/mcp` and `teff mcp list` show.
    pub fn label(self) -> &'static str {
        match self {
            ServerSource::Global => "global",
            ServerSource::Project => "project",
            ServerSource::McpJson => "mcp.json",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerDef {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub enabled: bool,
    pub default: McpSetting,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    /// The user trusts this server's read-only hints (`trust_hints`).
    pub trust_hints: bool,
    /// The file it came from.
    pub source: PathBuf,
    pub kind: ServerSource,
}

impl ServerDef {
    fn from_config(name: &str, s: &McpServer, source: PathBuf, kind: ServerSource) -> Self {
        ServerDef {
            name: name.to_string(),
            command: s.command.clone(),
            args: s.args.clone(),
            env: s.env.clone(),
            url: s.url.clone(),
            headers: s.headers.clone(),
            enabled: s.enabled,
            default: setting_of(s.default),
            allow: s.allow.clone(),
            ask: s.ask.clone(),
            deny: s.deny.clone(),
            trust_hints: s.trust_hints,
            source,
            kind,
        }
    }

    /// `stdio` or `http`.
    pub fn transport(&self) -> &'static str {
        if self.command.is_some() { "stdio" } else { "http" }
    }

    /// The command line or the URL.
    pub fn target(&self) -> String {
        match (&self.command, &self.url) {
            (Some(c), _) if self.args.is_empty() => c.clone(),
            (Some(c), _) => format!("{c} {}", self.args.join(" ")),
            (None, Some(u)) => u.clone(),
            (None, None) => "-".into(),
        }
    }

    /// What identifies the server's tools across sessions (the catalogue cache key).
    pub fn identity(&self) -> String {
        format!(
            "{}\u{0}{}\u{0}{}\u{0}{}",
            self.name,
            self.command.as_deref().unwrap_or(""),
            self.args.join("\u{1}"),
            self.url.as_deref().unwrap_or("")
        )
    }
}

pub(crate) fn setting_of(d: ToolDecision) -> McpSetting {
    match d {
        ToolDecision::Allow => McpSetting::Allow,
        ToolDecision::Ask => McpSetting::Ask,
        ToolDecision::Deny => McpSetting::Deny,
    }
}

pub(crate) fn setting_name(s: McpSetting) -> &'static str {
    match s {
        McpSetting::Allow => "allow",
        McpSetting::Ask => "ask",
        McpSetting::Deny => "deny",
    }
}

/// The server names a `config.toml` text declares under `[mcp.servers]`.
pub fn server_names_in(toml_text: &str) -> Vec<String> {
    let Ok(value) = toml_text.parse::<toml::Table>() else {
        return Vec::new();
    };
    value
        .get("mcp")
        .and_then(|m| m.get("servers"))
        .and_then(toml::Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default()
}

/// `servers` of an `mcp.json` text; a broken file is an error naming the problem.
fn mcp_json_servers(text: &str) -> Result<BTreeMap<String, McpServer>, String> {
    #[derive(serde::Deserialize)]
    struct File {
        #[serde(default)]
        servers: BTreeMap<String, McpServer>,
    }
    serde_json::from_str::<File>(text)
        .map(|f| f.servers)
        .map_err(|e| e.to_string())
}

/// Every server definition, sorted by name, and load warnings. The merged settings already
/// hold the `config.toml` servers (trust-filtered); the sources are read from the files, and
/// `mcp.json` is read only when the project's surface is trusted.
pub fn load_defs(settings: &Settings, home: &TeffHome, root: &Path) -> (Vec<ServerDef>, Vec<String>) {
    let trusted = !matches!(settings.trust, TrustState::NeedsApproval { .. });
    let global = home.config_toml();
    let project = root.join(".teff").join("config.toml");
    let in_project = if trusted {
        std::fs::read_to_string(&project)
            .map(|t| server_names_in(&t))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut defs: BTreeMap<String, ServerDef> = settings
        .config
        .mcp
        .servers
        .iter()
        .map(|(name, s)| {
            let (path, kind) = if in_project.contains(name) {
                (project.clone(), ServerSource::Project)
            } else {
                (global.clone(), ServerSource::Global)
            };
            (name.clone(), ServerDef::from_config(name, s, path, kind))
        })
        .collect();
    let mut warnings = Vec::new();
    let json = mcp_json_path(root);
    if trusted && let Ok(text) = std::fs::read_to_string(&json) {
        match mcp_json_servers(&text) {
            Ok(servers) => {
                for (name, s) in servers {
                    let def = ServerDef::from_config(&name, &s, json.clone(), ServerSource::McpJson);
                    defs.insert(name, def);
                }
            }
            Err(e) => warnings.push(format!("{} is ignored: {e}", json.display())),
        }
    }
    for d in defs.values() {
        if d.command.is_none() && d.url.is_none() {
            warnings.push(format!("mcp server {} has neither `command` nor `url`", d.name));
        }
    }
    (defs.into_values().collect(), warnings)
}

pub(crate) fn mcp_json_path(root: &Path) -> PathBuf {
    root.join(".teff").join("mcp.json")
}

/// Expands every `${VAR}` in `value` through `lookup`; a missing variable is an error naming
/// it.
pub fn expand_vars(value: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else {
            return Err(format!("unclosed `${{` in `{value}`"));
        };
        let name = &after[..end];
        match lookup(name) {
            Some(v) => out.push_str(&v),
            None => return Err(format!("environment variable {name} is not set")),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Write-back

/// Sets one key of `name`'s entry in the file it came from.
pub(crate) fn write_key(def: &ServerDef, key: &str, value: Value) -> Result<(), String> {
    match def.kind {
        ServerSource::McpJson => write_json_key(&def.source, &def.name, key, value),
        ServerSource::Global | ServerSource::Project => {
            write_toml_key(&def.source, &def.name, key, toml_value(&value)?)
        }
    }
}

fn toml_value(v: &Value) -> Result<toml_edit::Value, String> {
    Ok(match v {
        Value::Bool(b) => (*b).into(),
        Value::String(s) => s.as_str().into(),
        Value::Array(items) => {
            let mut a = toml_edit::Array::new();
            for i in items {
                a.push(toml_value(i)?);
            }
            toml_edit::Value::Array(a)
        }
        Value::Object(map) => {
            let mut t = toml_edit::InlineTable::new();
            for (k, i) in map {
                t.insert(k, toml_value(i)?);
            }
            toml_edit::Value::InlineTable(t)
        }
        other => return Err(format!("cannot write {other} to a config file")),
    })
}

fn read_doc(path: &Path) -> Result<toml_edit::DocumentMut, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    text.parse()
        .map_err(|e: toml_edit::TomlError| format!("{}: {}", path.display(), e.message()))
}

fn write_text(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The `[mcp.servers.<name>]` table of `doc`, created when missing.
fn server_table<'d>(doc: &'d mut toml_edit::DocumentMut, name: &str) -> Result<&'d mut toml_edit::Table, String> {
    let mut table = doc.as_table_mut();
    for seg in ["mcp", "servers", name] {
        let item = table.entry(seg).or_insert_with(|| {
            let mut t = toml_edit::Table::new();
            t.set_implicit(seg != name);
            toml_edit::Item::Table(t)
        });
        table = item
            .as_table_mut()
            .ok_or_else(|| format!("`{seg}` is not a table"))?;
    }
    Ok(table)
}

fn write_toml_key(path: &Path, name: &str, key: &str, value: toml_edit::Value) -> Result<(), String> {
    let mut doc = read_doc(path)?;
    let table = server_table(&mut doc, name)?;
    match table.get_mut(key) {
        Some(item) => {
            let mut value = value;
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = toml_edit::Item::Value(value);
        }
        None => {
            table.insert(key, toml_edit::Item::Value(value));
        }
    }
    write_text(path, &doc.to_string())
}

fn read_json(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Default::default())),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

fn write_json_key(path: &Path, name: &str, key: &str, value: Value) -> Result<(), String> {
    let mut root = read_json(path)?;
    let entry = root
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?
        .entry("servers")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .ok_or_else(|| format!("`servers` in {} is not an object", path.display()))?
        .entry(name.to_string())
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .ok_or_else(|| format!("`servers.{name}` in {} is not an object", path.display()))?;
    entry.insert(key.to_string(), value);
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())? + "\n";
    write_text(path, &text)
}

// ---------------------------------------------------------------------------------------
// `teff mcp add | rm`

/// `teff mcp add`.
#[derive(Clone, Debug, Default)]
pub struct AddRequest {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
    pub env: Vec<(String, String)>,
    pub project: bool,
    pub enable: bool,
}

fn is_reference(value: &str) -> bool {
    let v = value.trim();
    v.starts_with("${") && v.ends_with('}') && v[2..v.len() - 1].chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n == "authorization" || ["token", "key", "secret", "password"].iter().any(|w| n.contains(w))
}

/// Refuses a header or env value that looks like a literal secret: `Bearer` followed by a
/// value that is not `${...}`, or a key named like a credential holding anything but a
/// `${VAR}` reference. The error shows the `${VAR}` form to use instead.
pub fn check_literal_secret(what: &str, key: &str, value: &str) -> Result<(), String> {
    let var = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' })
        .collect::<String>();
    let trimmed = value.trim();
    let scheme = trimmed.split_once(char::is_whitespace);
    if let Some((word, rest)) = scheme
        && word.eq_ignore_ascii_case("bearer")
    {
        if is_reference(rest) {
            return Ok(());
        }
        return Err(format!(
            "{what} {key} holds a literal secret; teff never writes one. Use {key}=\"Bearer ${{{var}}}\" and set {var} in the environment"
        ));
    }
    if secret_name(key) && !is_reference(trimmed) {
        return Err(format!(
            "{what} {key} holds a literal secret; teff never writes one. Use {key}=\"${{{var}}}\" and set {var} in the environment"
        ));
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn target_path(home: &TeffHome, root: &Path, project: bool) -> PathBuf {
    if project {
        root.join(".teff").join("config.toml")
    } else {
        home.config_toml()
    }
}

/// Writes `[mcp.servers.<name>]` to the global (default) or the project `config.toml`.
/// Returns the file written.
pub fn add_server(home: &TeffHome, root: &Path, req: &AddRequest) -> Result<PathBuf, String> {
    if !valid_name(&req.name) {
        return Err(format!("`{}` is not a server name (letters, digits, `-`, `_`)", req.name));
    }
    match (&req.command, &req.url) {
        (Some(_), Some(_)) => return Err("give --command or --url, not both".into()),
        (None, None) => return Err("give --command <cmd> or --url <url>".into()),
        _ => {}
    }
    if req.url.is_some() && !req.args.is_empty() {
        return Err("--arg goes with --command".into());
    }
    for (k, v) in &req.headers {
        check_literal_secret("header", k, v)?;
    }
    for (k, v) in &req.env {
        check_literal_secret("env", k, v)?;
    }
    let path = target_path(home, root, req.project);
    let mut doc = read_doc(&path)?;
    if doc
        .get("mcp")
        .and_then(|m| m.get("servers"))
        .and_then(|s| s.get(&req.name))
        .is_some()
    {
        return Err(format!("{} already defines mcp server {}", path.display(), req.name));
    }
    let table = server_table(&mut doc, &req.name)?;
    table.insert("enabled", toml_edit::value(req.enable));
    if let Some(c) = &req.command {
        table.insert("command", toml_edit::value(c.as_str()));
        let mut args = toml_edit::Array::new();
        for a in &req.args {
            args.push(a.as_str());
        }
        table.insert("args", toml_edit::value(args));
    }
    if let Some(u) = &req.url {
        table.insert("url", toml_edit::value(u.as_str()));
    }
    for (key, pairs) in [("headers", &req.headers), ("env", &req.env)] {
        if pairs.is_empty() {
            continue;
        }
        let mut t = toml_edit::InlineTable::new();
        for (k, v) in pairs {
            t.insert(k, v.as_str().into());
        }
        table.insert(key, toml_edit::value(t));
    }
    write_text(&path, &doc.to_string())?;
    Ok(path)
}

/// Whether the global (default) or project `config.toml` defines `name`, and where.
pub fn server_file(home: &TeffHome, root: &Path, name: &str, project: bool) -> Option<PathBuf> {
    let path = target_path(home, root, project);
    let text = std::fs::read_to_string(&path).ok()?;
    server_names_in(&text).iter().any(|n| n == name).then_some(path)
}

/// Removes `[mcp.servers.<name>]` from the global (default) or project `config.toml`.
pub fn remove_server(home: &TeffHome, root: &Path, name: &str, project: bool) -> Result<PathBuf, String> {
    let path = target_path(home, root, project);
    let mut doc = read_doc(&path)?;
    let servers = doc
        .get_mut("mcp")
        .and_then(|m| m.get_mut("servers"))
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| format!("{} defines no mcp server {name}", path.display()))?;
    if servers.remove(name).is_none() {
        return Err(format!("{} defines no mcp server {name}", path.display()));
    }
    write_text(&path, &doc.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_names_the_missing_variable() {
        let look = |n: &str| (n == "A").then(|| "1".to_string());
        assert_eq!(expand_vars("x${A}y${A}", look).unwrap(), "x1y1");
        assert_eq!(expand_vars("plain", look).unwrap(), "plain");
        assert_eq!(
            expand_vars("Bearer ${NOPE}", look).unwrap_err(),
            "environment variable NOPE is not set"
        );
        assert!(expand_vars("${A", look).is_err());
    }

    #[test]
    fn literal_secrets_are_refused_with_the_reference_form() {
        let e = check_literal_secret("header", "Authorization", "Bearer abc").unwrap_err();
        assert!(e.contains("Authorization=\"Bearer ${AUTHORIZATION}\""), "{e}");
        assert!(check_literal_secret("header", "Authorization", "Bearer ${TOK}").is_ok());
        assert!(check_literal_secret("env", "GITHUB_TOKEN", "ghp_x").is_err());
        assert!(check_literal_secret("env", "API_KEY", "${MY_KEY}").is_ok());
        assert!(check_literal_secret("env", "LOG_LEVEL", "debug").is_ok());
        assert!(check_literal_secret("header", "X-Secret", "s3").is_err());
    }
}
