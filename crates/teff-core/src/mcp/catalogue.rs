//! The tool catalogue: what `tools/list` returned, hashed for pinning, and the names cache
//! the prompt block reads at session open (connections finish in the background, after the
//! prefix is built).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pin {
    Unpinned,
    Pinned,
    /// The description pinned at approval differs from the current one.
    Changed { old: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub schema: Value,
    pub read_only: bool,
    pub destructive: bool,
    /// The server stated `readOnlyHint` or `destructiveHint`; false means both are defaults.
    pub hinted: bool,
    pub hash: String,
    pub pin: Pin,
}

impl ToolInfo {
    /// From one `tools/list` entry; a missing `destructiveHint` is true unless `readOnlyHint` is true.
    // [SOT:mcp:hints] hint defaults: an unannotated tool is destructive
    pub(crate) fn from_listed(tool: &Value) -> Option<ToolInfo> {
        let name = tool.get("name")?.as_str()?.to_string();
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let schema = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({"type": "object"}));
        let annotations = tool.get("annotations").filter(|a| !a.is_null());
        let stated = |k: &str| annotations.and_then(|a| a.get(k)).and_then(Value::as_bool);
        let read_only = stated("readOnlyHint").unwrap_or(false);
        let destructive = stated("destructiveHint").unwrap_or(!read_only);
        let hash = hash_with(&name, &description, &schema, annotations);
        Some(ToolInfo {
            read_only,
            destructive,
            hinted: stated("readOnlyHint").is_some() || stated("destructiveHint").is_some(),
            name,
            description,
            schema,
            hash,
            pin: Pin::Unpinned,
        })
    }

    /// `read-only`, `destructive`, `changed`, as they apply.
    pub fn tags(&self) -> Vec<&'static str> {
        let mut t = Vec::new();
        if self.read_only {
            t.push("read-only");
        }
        if self.destructive {
            t.push("destructive");
        }
        if matches!(self.pin, Pin::Changed { .. }) {
            t.push("changed");
        }
        t
    }
}

/// SHA-256 hex over the name, the description and the canonical JSON of the input schema.
pub fn schema_hash(name: &str, description: &str, schema: &Value) -> String {
    hash_with(name, description, schema, None)
}

fn hash_with(name: &str, description: &str, schema: &Value, annotations: Option<&Value>) -> String {
    let mut h = Sha256::new();
    h.update(name.as_bytes());
    h.update([0]);
    h.update(description.as_bytes());
    h.update([0]);
    h.update(canonical(schema).as_bytes());
    if let Some(a) = annotations {
        h.update([0]);
        h.update(canonical(a).as_bytes());
    }
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Minified JSON with object keys sorted at every level.
pub(crate) fn canonical(v: &Value) -> String {
    fn sorted(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                let ordered: BTreeMap<&String, Value> = map.iter().map(|(k, v)| (k, sorted(v))).collect();
                Value::Object(ordered.into_iter().map(|(k, v)| (k.clone(), v)).collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(v).to_string()
}

/// `<home>/cache/mcp-catalogue.json`: server identity to its tool names at the last connect.
pub(crate) struct NamesCache {
    path: PathBuf,
}

impl NamesCache {
    pub fn at(cache_dir: &Path) -> Self {
        NamesCache {
            path: cache_dir.join("mcp-catalogue.json"),
        }
    }

    fn read_all(&self) -> BTreeMap<String, Vec<String>> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn get(&self, identity: &str) -> Option<Vec<String>> {
        self.read_all().remove(identity)
    }

    /// Best effort: a failed write only costs the names in the next session's prompt.
    pub fn put(&self, identity: &str, names: Vec<String>) {
        let mut all = self.read_all();
        if all.get(identity) == Some(&names) {
            return;
        }
        all.insert(identity.to_string(), names);
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&all) {
            let _ = std::fs::write(&self.path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hash_ignores_key_order_but_not_content() {
        let a = schema_hash("t", "d", &json!({"type": "object", "properties": {"q": {"type": "string"}}}));
        let b = schema_hash("t", "d", &json!({"properties": {"q": {"type": "string"}}, "type": "object"}));
        assert_eq!(a, b);
        assert_ne!(a, schema_hash("t", "d2", &json!({"type": "object", "properties": {"q": {"type": "string"}}})));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn hints_come_from_annotations() {
        let t = ToolInfo::from_listed(&json!({
            "name": "wipe", "description": "Deletes.", "inputSchema": {"type": "object"},
            "annotations": {"destructiveHint": true}
        }))
        .unwrap();
        assert!(t.destructive && !t.read_only && t.hinted);
        assert_eq!(t.tags(), ["destructive"]);
    }

    #[test]
    fn a_missing_destructive_hint_defaults_to_true_unless_read_only() {
        let bare = ToolInfo::from_listed(&json!({"name": "x"})).unwrap();
        assert!(bare.destructive && !bare.read_only && !bare.hinted);
        let ro = ToolInfo::from_listed(&json!({"name": "x", "annotations": {"readOnlyHint": true}})).unwrap();
        assert!(!ro.destructive && ro.read_only && ro.hinted);
        let off = ToolInfo::from_listed(&json!({"name": "x", "annotations": {"destructiveHint": false}})).unwrap();
        assert!(!off.destructive && !off.read_only);
    }
}
