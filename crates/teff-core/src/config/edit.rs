//! `teff config [key] [value]` (plan section 4): show merged leaves with sources, or validate
//! and write one key keeping the file's comments and layout.

use std::path::{Path, PathBuf};

use serde_json::Value;
use teff_store::{ProjectRef, TeffHome};

use super::merge::{self, Parsed};
use super::rules;
use super::layers;
use super::{
    Config, ConfigError, ModelOverride, Provider, Result, Settings, Sources, Workflow, compact_order,
    config, io, leaves, read_optional, to_json, visible_leaves, workflow,
};

/// Which file `set` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Global,
    Project,
}

/// The lines `teff config [key]` prints: `key = value  # source`. A key selects that leaf or
/// every leaf below it; one that selects nothing is [`ConfigError::UnknownKey`].
pub fn show(settings: &Settings, sources: &Sources, key: Option<&str>) -> Result<Vec<String>> {
    // Bare `teff config` leaves hidden keys out; a named key or table still reaches them.
    let leaves = if key.is_some() { leaves(settings, sources) } else { visible_leaves(settings, sources) };
    let selected: Vec<String> = leaves
        .iter()
        .filter(|l| key.is_none_or(|k| l.key == k || l.key.starts_with(&format!("{k}."))))
        .map(|l| format!("{} = {}  # {}", l.key, render(&l.value), l.source))
        .collect();
    match key {
        Some(k) if selected.is_empty() => Err(unknown(k, leaves.iter().map(|l| l.key.as_str()))),
        _ => Ok(selected),
    }
}

/// The lines `teff config --origin [key]` prints: `key = value  # <layer> <file>:<line>`.
pub fn show_origin(settings: &Settings, sources: &Sources, key: Option<&str>) -> Result<Vec<String>> {
    let leaves = leaves(settings, sources);
    let selected: Vec<String> = leaves
        .iter()
        .filter(|l| key.is_none_or(|k| l.key == k || l.key.starts_with(&format!("{k}."))))
        .map(|l| {
            let origin = sources.origin(&l.key).map_or_else(|| "builtin".to_string(), layers::Origin::describe);
            format!("{} = {}  # {origin}", l.key, render(&l.value))
        })
        .collect();
    match key {
        Some(k) if selected.is_empty() => Err(unknown(k, leaves.iter().map(|l| l.key.as_str()))),
        _ => Ok(selected),
    }
}

/// The error for a key no file knows, with the nearest known keys.
pub(crate) fn unknown_key(key: &str) -> ConfigError {
    let known = known_keys();
    unknown(key, known.iter().map(String::as_str))
}

/// Whether `key` names a field of an agent table; the mailbox keys under `workflow.agents` have no second dot.
pub(crate) fn is_agent_table_key(key: &str) -> bool {
    key.strip_prefix("workflow.agents.").is_some_and(|rest| rest.contains('.'))
}

/// Validates `value` for `key` (`rules::check` included) and writes it to the global or project
/// file; `workflow.<path>` keys go to the folder's `workflow.toml`, or its `workflow.json` when only that exists. `value` is read as a TOML (or JSON) value
/// when it parses as one the key accepts, else as a string; a role key takes a bare
/// `provider/model` as a one-element list. A refused value writes nothing. Returns the file
/// written.
pub fn set(
    home: &TeffHome,
    project: &ProjectRef,
    key: &str,
    value: &str,
    target: Target,
) -> Result<PathBuf> {
    if is_agent_table_key(key) {
        return Err(unknown_key(key));
    }
    let dir = match target {
        Target::Global => home.root().to_path_buf(),
        Target::Project => project.root.join(".teff"),
    };
    let config_path = merge::normalise_path(&dir.join("config.toml"));
    let (mut workflow_path, mut format) = layers::workflow_path(&dir);
    if format == layers::Format::Json && !workflow_path.exists() {
        // Neither file exists: a new one is version 2, so the v2-only keys are accepted.
        workflow_path = merge::normalise_path(&dir.join("workflow.toml"));
        format = layers::Format::Toml;
    }
    let new_text = match (key.strip_prefix("workflow."), format) {
        (Some(rel), layers::Format::Json) => set_json(&workflow_path, key, rel, value)?,
        (Some(rel), layers::Format::Toml) => set_workflow_toml(&workflow_path, key, rel, value)?,
        (None, _) => {
            let text = read_optional(&config_path)?.unwrap_or_default();
            set_toml(home, &project.root, &config_path, &text, key, value)?
        }
    };
    let path = if key.starts_with("workflow.") {
        workflow_path
    } else {
        config_path
    };
    std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
    std::fs::write(&path, new_text).map_err(io("write", &path))?;
    Ok(path)
}

impl Target {
    /// [`set`] for several `config.toml` keys: one read and one write, and a refused value writes nothing.
    pub fn set_all(self, home: &TeffHome, project: &ProjectRef, pairs: &[(&str, &str)]) -> Result<PathBuf> {
        let dir = match self {
            Target::Global => home.root().to_path_buf(),
            Target::Project => project.root.join(".teff"),
        };
        let path = merge::normalise_path(&dir.join("config.toml"));
        let mut text = read_optional(&path)?.unwrap_or_default();
        for (key, value) in pairs {
            text = set_toml(home, &project.root, &path, &text, key, value)?;
        }
        std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
        std::fs::write(&path, text).map_err(io("write", &path))?;
        Ok(path)
    }
}

/// Whether `key` takes `value`, by the rule `set` applies; the error is the sentence the user reads.
// [SOT:config:set-check] `--set` pairs are checked by the same rule as `teff config`.
pub fn check_value(key: &str, value: &str) -> std::result::Result<(), String> {
    if is_agent_table_key(key) || !is_known_key(key) {
        return Err(unknown_sentence(key));
    }
    let mut last = None;
    for candidate in json_candidates(value) {
        match rules::check(key, &candidate) {
            Ok(()) => return Ok(()),
            Err(message) => last = Some(message),
        }
    }
    Err(refused_sentence(key, value, last.as_deref().unwrap_or(""), None))
}

fn is_known_key(key: &str) -> bool {
    known_keys().iter().any(|k| k == key) || super::schema::Registry::shared().get(key).is_some()
}

fn json_candidates(value: &str) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(v) = toml::from_str::<toml::Table>(&format!("v = {value}"))
        .ok()
        .and_then(|mut t| t.remove("v"))
        .and_then(|v| serde_json::to_value(v).ok())
    {
        out.push(v);
    }
    out.push(Value::String(value.to_string()));
    out
}

fn unknown_sentence(key: &str) -> String {
    let mut ranked: Vec<(usize, String)> =
        known_keys().into_iter().map(|k| (distance(key, &k), k)).collect();
    ranked.sort();
    ranked.dedup_by(|a, b| a.1 == b.1);
    let names: Vec<String> = ranked.into_iter().take(3).map(|(_, k)| k).collect();
    if names.is_empty() {
        format!("No setting named {key}.")
    } else {
        format!("No setting named {key}. Nearest: {}.", names.join(", "))
    }
}

fn refused_sentence(key: &str, value: &str, old: &str, path: Option<&Path>) -> String {
    let shown = match rules::display_value(key, Value::String(value.to_string())) {
        Value::String(s) => s,
        _ => value.to_string(),
    };
    let takes = super::schema::Registry::shared()
        .get(key)
        .and_then(|k| k.range_text())
        .or_else(|| rules::rule(key).and_then(|r| r.kind.label()))
        .unwrap_or_else(|| "a value it accepts".to_string());
    let mut message = format!("{key} does not accept \"{shown}\". It takes: {takes}");
    if !old.trim().is_empty() {
        message.push_str(&format!(" ({old})"));
    }
    message.push('.');
    if let Some(path) = path {
        message.push_str(&format!(" Nothing was changed in {}.", merge::normalise_path(path).display()));
    }
    message
}

fn candidate_error(key: &str, value: &str, error: ConfigError) -> ConfigError {
    match error {
        ConfigError::Invalid { path, message } => {
            if message.contains("literal key") || message.contains("does not name an environment variable") {
                ConfigError::Invalid { path, message }
            } else {
                let message = refused_sentence(key, value, &message, Some(&path));
                ConfigError::Invalid { path, message }
            }
        }
        ConfigError::Parse { path, message, .. } => {
            let old = message
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| {
                    !l.is_empty()
                        && !l.contains("line ")
                        && !l.contains("column")
                        && !l.starts_with('|')
                        && !l.starts_with('^')
                        && !l.contains("-->")
                })
                .unwrap_or("");
            let message = refused_sentence(key, value, old, Some(&path));
            ConfigError::Invalid { path, message }
        }
        other => other,
    }
}

/// `text` (the content of `path`) with `key` set, checked as a load would.
fn set_toml(home: &TeffHome, root: &Path, path: &Path, text: &str, key: &str, value: &str) -> Result<String> {
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        let at = e.span().map_or(0, |s| s.start);
        merge::parse_error(path, text, at, e.message())
    })?;
    let segs: Vec<&str> = key.split('.').collect();
    let mut candidates = Vec::new();
    if let Ok(v) = value.parse::<toml_edit::Value>() {
        candidates.push(v);
    }
    candidates.push(toml_edit::Value::from(value));
    // A compaction share is checked against the other one as the layers merge it.
    let merged = match key {
        "context.compact_at" | "context.compact_hard" => {
            let session = layers::session_overrides();
            Some(layers::resolve(home, root, session, layers::builtin_registry(), false)?.config)
        }
        _ => None,
    };
    try_candidates(path, key, value, candidates, |v| {
        let mut d = doc.clone();
        insert_toml(d.as_table_mut(), &segs, v).map_err(|message| ConfigError::Invalid {
            path: merge::normalise_path(path),
            message,
        })?;
        let out = d.to_string();
        let mut parsed = config::parse(path, &out)?;
        if let (Some(mut pair), Some(new)) = (merged.clone(), merge::get_path(&parsed.value, key)) {
            merge::set_path(&mut pair, key, new.clone());
            parsed.refused.extend(compact_order(&pair).map(|message| (key.to_string(), message)));
        }
        Ok((parsed, out))
    })
}

/// `workflow.<rel>` in a `workflow.toml`: written under its v2 name, checked as a load would.
fn set_workflow_toml(path: &Path, key: &str, rel: &str, value: &str) -> Result<String> {
    let text = read_optional(path)?.unwrap_or_default();
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
        let at = e.span().map_or(0, |s| s.start);
        merge::parse_error(path, &text, at, e.message())
    })?;
    let v2 = workflow::v2_key(rel).unwrap_or_else(|| rel.to_string());
    let segs: Vec<&str> = v2.split('.').collect();
    let mut candidates = Vec::new();
    if let Ok(v) = value.parse::<toml_edit::Value>() {
        candidates.push(v);
    }
    candidates.push(toml_edit::Value::from(value));
    // A role takes a bare `provider/model` as a one-element list.
    if rules::rule(key).is_some_and(|r| r.kind == rules::ValueKind::ModelList) {
        // A TOML value is read only as TOML: `["a/b", "bad"]` must not become one model.
        if candidates.len() > 1 {
            candidates.truncate(1);
        }
        for c in &mut candidates {
            if let Some(s) = c.as_str() {
                *c = toml_edit::Value::Array([s].into_iter().collect());
            }
        }
    }
    let registry = layers::builtin_registry();
    try_candidates(path, key, value, candidates, |v| {
        let mut d = doc.clone();
        insert_toml(d.as_table_mut(), &segs, v).map_err(|message| ConfigError::Invalid {
            path: merge::normalise_path(path),
            message,
        })?;
        let out = d.to_string();
        let file = workflow::parse_toml(path, &out, registry)?;
        Ok((file.parsed, out))
    })
}

fn set_json(path: &Path, key: &str, rel: &str, value: &str) -> Result<String> {
    let root: Value = match read_optional(path)? {
        Some(text) => serde_json::from_str(&text).map_err(|e| ConfigError::Parse {
            path: merge::normalise_path(path),
            line: e.line(),
            column: e.column(),
            message: e.to_string(),
        })?,
        None => Value::Object(Default::default()),
    };
    let segs: Vec<&str> = rel.split('.').collect();
    let mut candidates = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(value) {
        candidates.push(v);
    }
    candidates.push(Value::String(value.to_string()));
    // A role takes a bare `provider/model` as a one-element list (a shell strips JSON quotes).
    if rules::rule(key).is_some_and(|r| r.kind == rules::ValueKind::ModelList) {
        // A JSON value is read only as JSON: `["a/b", "bad"]` must not become one model.
        if candidates.len() > 1 {
            candidates.truncate(1);
        }
        for c in &mut candidates {
            if c.is_string() {
                *c = Value::Array(vec![c.take()]);
            }
        }
    }
    try_candidates(path, key, value, candidates, |v| {
        let mut r = root.clone();
        insert_json(&mut r, &segs, v).map_err(|message| ConfigError::Invalid {
            path: merge::normalise_path(path),
            message,
        })?;
        let out = serde_json::to_string_pretty(&r).expect("JSON values serialise") + "\n";
        Ok((workflow::parse(path, &out)?, out))
    })
}

/// Tries each reading of the value; the first that validates without making `key` unknown or
/// refused wins. All failing reports the first failure.
fn try_candidates<V>(
    path: &Path,
    key: &str,
    value: &str,
    candidates: Vec<V>,
    attempt: impl Fn(V) -> Result<(Parsed, String)>,
) -> Result<String> {
    let mut first = None;
    for v in candidates {
        let outcome = attempt(v).and_then(|(parsed, out)| {
            let rel = key.strip_prefix("workflow.").unwrap_or(key);
            let hit = parsed.unknown.iter().any(|u| {
                u == rel || rel.starts_with(&format!("{u}.")) || u.starts_with(&format!("{rel}."))
            });
            if hit {
                let known = known_keys();
                return Err(unknown(key, known.iter().map(String::as_str)));
            }
            let under = |k: &str| k == key || k.starts_with(&format!("{key}.")) || key.starts_with(&format!("{k}."));
            if let Some((_, message)) = parsed.refused.iter().find(|(k, _)| under(k)) {
                return Err(ConfigError::Invalid {
                    path: merge::normalise_path(path),
                    message: message.clone(),
                });
            }
            if parsed.yolo && rel == "permissions.mode" {
                return Err(ConfigError::Invalid {
                    path: merge::normalise_path(path),
                    message: "yolo is set per project with /mode, never in a file".into(),
                });
            }
            Ok(out)
        });
        match outcome {
            Ok(out) => return Ok(out),
            Err(e) => {
                first.get_or_insert(candidate_error(key, value, e));
            }
        }
    }
    Err(first.expect("at least one candidate"))
}

fn insert_toml(
    table: &mut dyn toml_edit::TableLike,
    segs: &[&str],
    mut value: toml_edit::Value,
) -> std::result::Result<(), String> {
    let (first, rest) = segs.split_first().ok_or("empty key")?;
    if rest.is_empty() {
        // Replace the item in place: the key keeps its decor (the comment lines above it) and
        // the value keeps its inline comment.
        if let Some(item) = table.get_mut(first) {
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = toml_edit::Item::Value(value);
        } else {
            table.insert(first, toml_edit::Item::Value(value));
        }
        return Ok(());
    }
    let item = table.entry(first).or_insert_with(|| {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        toml_edit::Item::Table(t)
    });
    let inner = item
        .as_table_like_mut()
        .ok_or_else(|| format!("`{first}` is not a table"))?;
    insert_toml(inner, rest, value)
}

fn insert_json(root: &mut Value, segs: &[&str], value: Value) -> std::result::Result<(), String> {
    let (last, parents) = segs.split_last().ok_or("empty key")?;
    let mut cur = root;
    for seg in parents {
        let obj = cur
            .as_object_mut()
            .ok_or_else(|| format!("`{seg}` is not inside an object"))?;
        cur = obj
            .entry(seg.to_string())
            .or_insert_with(|| Value::Object(Default::default()));
    }
    cur.as_object_mut()
        .ok_or_else(|| format!("`{last}` is not inside an object"))?
        .insert(last.to_string(), value);
    Ok(())
}

/// Every key of the default config and workflow. A dummy provider/model is inserted so
/// `providers.<id>` and model override keys have nearest-key suggestions.
fn known_keys() -> Vec<String> {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "_".into(),
        Provider {
            models: [("_".into(), ModelOverride::default())].into(),
            ..Default::default()
        },
    );
    let mut keys: Vec<String> = merge::flatten(&to_json(&cfg), "")
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    keys.extend(
        merge::flatten(&to_json(&Workflow::default()), "workflow")
            .into_iter()
            .map(|(k, _)| k),
    );
    keys
}

fn unknown<'a>(key: &str, known: impl Iterator<Item = &'a str>) -> ConfigError {
    let mut ranked: Vec<(usize, &str)> = known.map(|k| (distance(key, k), k)).collect();
    ranked.sort();
    ranked.dedup_by(|a, b| a.1 == b.1);
    ConfigError::UnknownKey {
        key: key.to_string(),
        nearest: ranked
            .into_iter()
            .take(3)
            .map(|(_, k)| k.to_string())
            .collect(),
    }
}

/// Levenshtein distance over characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// `null` (an optional key not set) prints as `unset`; everything else as JSON.
fn render(v: &Value) -> String {
    match v {
        Value::Null => "unset".into(),
        other => other.to_string(),
    }
}
