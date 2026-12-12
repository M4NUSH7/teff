//! `teff workflow show` and `teff workflow keys`: the resolved workflow with the layer of each value, and the key reference from the registry.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::config::leaves;
use crate::config::rules::ValueKind;
use crate::config::schema::Registry;
use crate::config::schema::presets::DEFAULT_PRESET;
use crate::config::schema::{ConfigFile, Key};
use crate::config::{Settings, Sources};

/// The lines to print and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

/// The format of the key reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Md,
    Json,
}

// [SOT:cmd:workflow] `show` lists every `workflow.` and `hooks.` value with its layer, then what is off.
pub fn show(settings: &Settings, sources: &Sources) -> Report {
    let all = leaves(settings, sources);
    let preset = all
        .iter()
        .find_map(|leaf| leaf.source.strip_prefix("preset "))
        .unwrap_or(DEFAULT_PRESET)
        .to_string();

    let mut listed: Vec<(String, Value, String)> = Vec::new();
    for leaf in &all {
        if !wanted(&leaf.key) || leaf.key == "workflow.stage" {
            continue;
        }
        listed.push((leaf.key.clone(), leaf.value.clone(), origin_text(sources, &leaf.key)));
    }
    listed.sort_by(|a, b| a.0.cmp(&b.0));

    let off: Vec<String> = listed
        .iter()
        .filter(|(_, value, _)| is_off(value))
        .map(|(key, value, _)| format!("{key} = {}", value_text(value)))
        .collect();

    let mut bodies: Vec<(String, String)> = listed
        .into_iter()
        .map(|(key, value, origin)| (format!("{key} = {}", value_text(&value)), origin))
        .collect();
    let stage_origin = origin_text(sources, "workflow.stage");
    for stage in &settings.workflow.stage {
        let body = match (&stage.run, &stage.agent) {
            (Some(run), _) => format!("stage {} after {}: run {run}", stage.id, stage.after),
            (None, Some(agent)) => format!("stage {} after {}: agent {agent}", stage.id, stage.after),
            (None, None) => format!("stage {} after {}", stage.id, stage.after),
        };
        bodies.push((body, stage_origin.clone()));
    }

    let width = bodies.iter().map(|(body, _)| body.chars().count()).max().unwrap_or(0);
    let mut lines = vec![format!("workflow {preset}")];
    lines.extend(sources.notes().iter().cloned());
    lines.extend(bodies.iter().map(|(body, origin)| format!("{body:<width$} [{origin}]")));
    if off.is_empty() {
        lines.push("off: nothing".to_string());
    } else {
        lines.push("off:".to_string());
        lines.extend(off);
    }
    Report { lines, code: 0 }
}

/// The key reference of `Registry::shared()`.
pub fn keys(format: Format) -> String {
    keys_of(Registry::shared(), format)
}

/// The key reference of `registry`, so a test can add a row and see it in both formats.
pub fn keys_of(registry: &Registry, format: Format) -> String {
    let rows: Vec<&Key> = registry
        .all()
        .iter()
        .filter(|key| key.path.starts_with("workflow.") || key.path.starts_with("hooks."))
        .collect();
    match format {
        Format::Md => markdown(&rows),
        Format::Json => schema_of(&rows),
    }
}

fn wanted(key: &str) -> bool {
    key == "hooks" || key.starts_with("hooks.") || key.starts_with("workflow.")
}

fn origin_text(sources: &Sources, key: &str) -> String {
    sources.origin(key).map_or_else(|| "builtin".to_string(), |origin| origin.describe())
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn is_off(value: &Value) -> bool {
    match value {
        Value::Bool(on) => !on,
        Value::String(text) => matches!(text.as_str(), "off" | "never" | "none"),
        _ => false,
    }
}

fn markdown(rows: &[&Key]) -> String {
    let mut groups: BTreeMap<String, Vec<Key>> = BTreeMap::new();
    for key in rows.iter().copied() {
        groups.entry(table_heading(key)).or_default().push(key.clone());
    }
    let mut out = String::from("# teff workflow keys\n\n");
    for (heading, keys) in groups {
        out.push_str(&format!("### {heading}\n\n"));
        out.push_str(&Registry::from_keys(keys.clone()).render(true));
        out.push('\n');
        for key in &keys {
            for (label, text) in [("help", &key.help), ("why", &key.why), ("example", &key.example)] {
                if !text.trim().is_empty() {
                    out.push_str(&format!("- {label}: {text}\n"));
                }
            }
        }
        out.push('\n');
    }
    out
}

fn table_heading(key: &Key) -> String {
    let segs: Vec<&str> = key.path.split('.').collect();
    match key.file {
        ConfigFile::Workflow if segs.len() > 2 => format!("{}.{}", segs[0], segs[1]),
        ConfigFile::Workflow => "workflow".to_string(),
        ConfigFile::Config if segs.len() > 1 => segs[0].to_string(),
        ConfigFile::Config => key.path.to_string(),
    }
}

fn schema_of(rows: &[&Key]) -> String {
    let mut properties = Map::new();
    properties.insert("extends".to_string(), json!({"type": "string"}));
    for key in rows.iter().copied() {
        let segs: Vec<&str> = key.file_path().split('.').collect();
        let leaf = leaf_schema(key);
        match (key.file, segs.as_slice()) {
            (ConfigFile::Workflow, ["stage", rest @ ..]) if !rest.is_empty() => {
                insert_field(&mut properties, "stage", rest, leaf);
            }
            (ConfigFile::Config, ["hooks", rest @ ..]) if !rest.is_empty() => {
                insert_field(&mut properties, "hooks", rest, leaf);
            }
            _ => insert_leaf(&mut properties, &segs, leaf),
        }
    }
    let mut document = Map::new();
    document.insert("$schema".to_string(), json!("https://json-schema.org/draft/2020-12/schema"));
    document.insert("title".to_string(), json!("teff workflow file"));
    document.insert("type".to_string(), json!("object"));
    document.insert("properties".to_string(), Value::Object(properties));
    document.insert("additionalProperties".to_string(), Value::Bool(false));
    serde_json::to_string_pretty(&Value::Object(document)).unwrap_or_default()
}

fn insert_leaf(properties: &mut Map<String, Value>, segs: &[&str], leaf: Value) {
    match segs {
        [] => {}
        [only] => {
            properties.insert((*only).to_string(), leaf);
        }
        [head, rest @ ..] => {
            let entry = properties.entry((*head).to_string()).or_insert_with(table_object);
            if let Some(nested) = entry.get_mut("properties").and_then(Value::as_object_mut) {
                insert_leaf(nested, rest, leaf);
            }
        }
    }
}

fn insert_field(properties: &mut Map<String, Value>, name: &str, segs: &[&str], leaf: Value) {
    let entry = properties.entry(name.to_string()).or_insert_with(array_of_objects);
    if let Some(nested) = entry.get_mut("items").and_then(|items| items.get_mut("properties")).and_then(Value::as_object_mut) {
        insert_leaf(nested, segs, leaf);
    }
}

fn table_object() -> Value {
    json!({"type": "object", "properties": {}})
}

fn array_of_objects() -> Value {
    json!({"type": "array", "items": {"type": "object", "properties": {}}})
}

fn leaf_schema(key: &Key) -> Value {
    let mut schema = Map::new();
    match key.kind.0 {
        ValueKind::Int { min, max } => {
            schema.insert("type".to_string(), json!("integer"));
            schema.insert("minimum".to_string(), json!(min));
            schema.insert("maximum".to_string(), json!(max));
        }
        ValueKind::Float { min, max } => {
            schema.insert("type".to_string(), json!("number"));
            schema.insert("minimum".to_string(), json!(min));
            schema.insert("maximum".to_string(), json!(max));
        }
        ValueKind::Choice(options) => {
            schema.insert("type".to_string(), json!("string"));
            let choices = options.iter().map(|choice| Value::String((*choice).to_string())).collect();
            schema.insert("enum".to_string(), Value::Array(choices));
        }
        ValueKind::Bool => {
            schema.insert("type".to_string(), json!("boolean"));
        }
        ValueKind::ModelList => array_of_string(&mut schema),
        ValueKind::DurationMs { .. } | ValueKind::Model | ValueKind::Text => {
            if is_list(key) {
                array_of_string(&mut schema);
            } else {
                schema.insert("type".to_string(), json!("string"));
            }
        }
    }
    schema.insert("description".to_string(), Value::String(key.doc.to_string()));
    if let Some(default) = &key.default
        && let Ok(value) = serde_json::to_value(default)
    {
        schema.insert("default".to_string(), value);
    }
    Value::Object(schema)
}

fn array_of_string(schema: &mut Map<String, Value>) {
    schema.insert("type".to_string(), json!("array"));
    schema.insert("items".to_string(), json!({"type": "string"}));
}

fn is_list(key: &Key) -> bool {
    key.range.is_some_and(|range| range.contains("[]")) || matches!(&key.default, Some(toml::Value::Array(_)))
}