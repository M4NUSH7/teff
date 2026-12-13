//! The old config names (`[local]`, the old judge value, `[judge.consent]` and `[agents.name]` tables): how a load refuses them and how a file is rewritten.

use std::path::Path;

use toml_edit::{Decor, DocumentMut, Item, RawString, Table, TableLike, Value};

use super::ConfigError;
use super::removed::{Dropped, Moved, Rewrite};

/// One old name: where it was, what replaces it (if anything) and the text a refusal gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Renamed {
    /// The key as the file knew it; a `*` segment is one name. `config.toml` keys have no prefix, `workflow.toml` keys start `workflow.`.
    pub key: &'static str,
    /// The old value that selects this entry; `None` when any value does.
    pub value: Option<&'static str>,
    /// The key that replaces it; `None` when nothing does.
    pub to: Option<&'static str>,
    /// What the refusal says between `was removed;` and `run teff config upgrade`.
    pub text: &'static str,
}

// [SOT:config:renamed-names] `TABLE`, `check`, `rewrite`: the old config names and what refuses or rewrites them.
pub const TABLE: &[Renamed] = &[
    Renamed { key: "local.judge", value: Some("laya"), to: Some("judge.mode"), text: "use judge.mode; the old value is now auto" },
    Renamed { key: "local.judge", value: None, to: Some("judge.mode"), text: "use judge.mode" },
    Renamed { key: "local.judge_remote_ok", value: None, to: None, text: "no longer used: decision sources need no consent step" },
    Renamed { key: "local.judge_redact", value: None, to: Some("judge.redact"), text: "use judge.redact" },
    Renamed { key: "local.judge_timeout_ms", value: None, to: Some("judge.timeout_ms"), text: "use judge.timeout_ms" },
    Renamed { key: "local.judge_cooldown_s", value: None, to: Some("judge.cooldown_s"), text: "use judge.cooldown_s" },
    Renamed { key: "local.judge_context_tokens", value: None, to: Some("judge.context_tokens"), text: "use judge.context_tokens" },
    Renamed { key: "local.judge_unsure_low", value: None, to: Some("judge.unsure_low"), text: "use judge.unsure_low" },
    Renamed { key: "local.judge_unsure_high", value: None, to: Some("judge.unsure_high"), text: "use judge.unsure_high" },
    Renamed { key: "local.judge_cascade", value: None, to: Some("judge.cascade"), text: "use judge.cascade" },
    Renamed { key: "local.judge_source", value: None, to: Some("judge.jev_gateway"), text: "use judge.jev_gateway" },
    Renamed { key: "judge.consent.*", value: None, to: None, text: "no longer used: decision sources need no consent step" },
    Renamed { key: "workflow.agents.*", value: None, to: None, text: "agents live in agent files; see docs/agents.md, \"Old agent tables\", or /help" },
];

/// The value the old judge value is rewritten to.
const NEW_MODE: &str = "auto";

/// The entry of a concrete key and its value, the one for that value first.
fn find(key: &str, value: Option<&str>) -> Option<&'static Renamed> {
    TABLE.iter().find(|e| super::schema::path_matches(e.key, key) && e.value.is_none_or(|v| value == Some(v)))
}

/// The `[agents.<name>]` tables that define an agent, with where each name starts.
fn agent_tables(root: &Table) -> Vec<(usize, String)> {
    let Some(agents) = root.get("agents").and_then(Item::as_table_like) else {
        return Vec::new();
    };
    agents
        .iter()
        .filter_map(|(name, item)| {
            let fields = item.as_table_like()?;
            let (field, _) = fields.iter().find(|(field, _)| super::workflow::is_def_field(name, field))?;
            let start = |table: &dyn TableLike, k: &str| table.get_key_value(k).and_then(|(key, _)| key.span()).map(|s| s.start);
            let offset = start(agents, name).or_else(|| start(fields, field)).unwrap_or_default();
            Some((offset, name.to_string()))
        })
        .collect()
}

/// Refuses the first old name in `text` with its position.
pub fn check(file: &Path, text: &str) -> Result<(), ConfigError> {
    // A text that does not parse is the caller's error to report.
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return Ok(());
    };
    let root = doc.as_table();
    let is = |name: &str| file.file_name().is_some_and(|n| n == name);
    let mut hits: Vec<(usize, String, &'static Renamed)> = Vec::new();
    if !is("workflow.toml") {
        let local = root.get("local").and_then(Item::as_table_like);
        let consent = root.get("judge").and_then(Item::as_table_like).and_then(|judge| judge.get("consent")).and_then(Item::as_table_like);
        for (table, old) in [("local", local), ("judge.consent", consent)] {
            let Some(old) = old else {
                continue;
            };
            for (k, item) in old.iter() {
                let key = format!("{table}.{k}");
                if let Some(entry) = find(&key, item.as_str())
                    && let Some(span) = old.get_key_value(k).and_then(|(key, _)| key.span())
                {
                    hits.push((span.start, key, entry));
                }
            }
        }
    }
    if !is("config.toml") {
        for (offset, name) in agent_tables(root) {
            let key = format!("workflow.agents.{name}");
            if let Some(entry) = find(&key, None) {
                hits.push((offset, key, entry));
            }
        }
    }
    let Some((offset, key, entry)) = hits.into_iter().min_by_key(|(offset, ..)| *offset) else {
        return Ok(());
    };
    let at = super::workflow::span_at(text, offset);
    Err(ConfigError::Removed {
        file: file.to_path_buf(),
        line: at.line,
        col: at.col,
        key,
        // The entry's text is the whole hint, so no `use <to>` is built beside it.
        to: None,
        note: entry.text.to_string(),
    })
}

/// Moves the old names of one file pair to their replacements; agent tables are only reported.
pub fn rewrite(workflow: &str, config: &str) -> Result<Rewrite, String> {
    let source: DocumentMut = workflow.parse().map_err(|e: toml_edit::TomlError| format!("workflow.toml: {e}"))?;
    let mut target: DocumentMut = config.parse().map_err(|e: toml_edit::TomlError| format!("config.toml: {e}"))?;
    let mut out = Rewrite {
        workflow: workflow.to_string(),
        config: config.to_string(),
        moved: Vec::new(),
        dropped: Vec::new(),
        kept: Vec::new(),
    };
    move_judge(&mut target, &mut out)?;
    drop_consent(&mut target, &mut out);
    if !(out.moved.is_empty() && out.dropped.is_empty() && out.kept.is_empty()) {
        out.config = target.to_string();
    }
    for (_, name) in agent_tables(source.as_table()) {
        let key = format!("workflow.agents.{name}");
        if let Some(entry) = find(&key, None) {
            out.dropped.push(Dropped { key, note: entry.text.to_string() });
        }
    }
    Ok(out)
}

/// Takes every old judge key out of `doc` and writes its replacement under `judge`.
fn move_judge(doc: &mut DocumentMut, out: &mut Rewrite) -> Result<(), String> {
    let Some(old) = doc.get_mut("local").and_then(Item::as_table_like_mut) else {
        return Ok(());
    };
    let keys: Vec<String> = old.iter().map(|(k, _)| k.to_string()).collect();
    let mut carry = String::new();
    let mut taken: Vec<(&'static str, String, Decor, Value)> = Vec::new();
    for k in keys {
        let from = format!("local.{k}");
        let Some(entry) = find(&from, old.get(&k).and_then(Item::as_str)) else {
            continue;
        };
        let Some(decor) = old.get_key_value(&k).map(|(key, _)| key.leaf_decor().clone()) else {
            continue;
        };
        let Some(item) = old.remove(&k) else {
            continue;
        };
        let mut value = item.into_value().map_err(|_| format!("config.toml: {from} is not a value"))?;
        let Some(to) = entry.to else {
            carry.push_str(&comments(decor.prefix()));
            carry.push_str(&comments(value.decor().suffix()));
            out.dropped.push(Dropped { key: from, note: entry.text.to_string() });
            continue;
        };
        if entry.value.is_some() {
            let kept = value.decor().clone();
            value = Value::from(NEW_MODE);
            *value.decor_mut() = kept;
        }
        taken.push((to, from, decor, value));
    }
    if taken.is_empty() && out.dropped.is_empty() {
        return Ok(());
    }
    let emptied = old.is_empty();
    place(doc, emptied)?;
    for (to, from, decor, value) in taken {
        let name = to.strip_prefix("judge.").unwrap_or(to);
        let judge = doc.get_mut("judge").and_then(Item::as_table_like_mut).ok_or("config.toml: `judge` is not a table")?;
        let moved = Moved { from, to: to.to_string() };
        if judge.contains_key(name) {
            carry.push_str(&comments(decor.prefix()));
            carry.push_str(&comments(value.decor().suffix()));
            out.kept.push(moved);
            continue;
        }
        judge.insert(name, Item::Value(value));
        if let Some((mut key, _)) = judge.get_key_value_mut(name) {
            *key.leaf_decor_mut() = decor;
            prepend(key.leaf_decor_mut(), &mut carry);
        }
        out.moved.push(moved);
    }
    if !carry.is_empty() {
        carry.push_str(doc.trailing().as_str().unwrap_or_default());
        doc.set_trailing(carry);
    }
    Ok(())
}

/// Takes the `[judge.consent]` table out of `doc`, reports each of its keys and keeps their comments.
fn drop_consent(doc: &mut DocumentMut, out: &mut Rewrite) {
    let Some(judge) = doc.get_mut("judge").and_then(Item::as_table_like_mut) else {
        return;
    };
    let Some(old) = judge.get("consent").and_then(Item::as_table_like) else {
        return;
    };
    let mut carry = String::new();
    let mut gone = Vec::new();
    if let Some(Item::Table(table)) = judge.get("consent") {
        carry.push_str(&comments(table.decor().prefix()));
        carry.push_str(&comments(table.decor().suffix()));
    }
    for (k, item) in old.iter() {
        let from = format!("judge.consent.{k}");
        let Some(entry) = find(&from, item.as_str()) else {
            continue;
        };
        if let Some((key, _)) = old.get_key_value(k) {
            carry.push_str(&comments(key.leaf_decor().prefix()));
        }
        if let Some(value) = item.as_value() {
            carry.push_str(&comments(value.decor().suffix()));
        }
        gone.push(Dropped { key: from, note: entry.text.to_string() });
    }
    if gone.is_empty() {
        return;
    }
    judge.remove("consent");
    out.dropped.append(&mut gone);
    if !carry.is_empty() {
        carry.push_str(doc.trailing().as_str().unwrap_or_default());
        doc.set_trailing(carry);
    }
}

/// Makes `judge` exist and drops an emptied old table; the old table becomes `judge` where it stands when it can.
fn place(doc: &mut DocumentMut, emptied: bool) -> Result<(), String> {
    let root = doc.as_table_mut();
    if !emptied {
        if !root.contains_key("judge") {
            root.insert("judge", Item::Table(Table::new()));
        }
        return Ok(());
    }
    let Some(decor) = root.get_key_value("local").map(|(key, _)| key.leaf_decor().clone()) else {
        return Ok(());
    };
    let Some(old) = root.remove("local") else {
        return Ok(());
    };
    if !root.contains_key("judge") {
        root.insert("judge", old);
        if let Some((mut key, _)) = root.get_key_value_mut("judge") {
            *key.leaf_decor_mut() = decor;
        }
        return Ok(());
    }
    let mut carry = comments(decor.prefix());
    if let Item::Table(table) = &old {
        carry.push_str(&comments(table.decor().prefix()));
        carry.push_str(&comments(table.decor().suffix()));
    }
    if let Some(Item::Table(judge)) = root.get_mut("judge") {
        prepend(judge.decor_mut(), &mut carry);
    } else if let Some((mut key, _)) = root.get_key_value_mut("judge") {
        prepend(key.leaf_decor_mut(), &mut carry);
    }
    Ok(())
}

/// The comment lines of a decor, one per line.
fn comments(raw: Option<&RawString>) -> String {
    let text = raw.and_then(RawString::as_str).unwrap_or_default();
    text.lines().map(str::trim).filter(|l| l.starts_with('#')).map(|l| format!("{l}\n")).collect()
}

/// Puts the waiting comments above the item that owns `decor`.
fn prepend(decor: &mut Decor, carry: &mut String) {
    if carry.is_empty() {
        return;
    }
    let old = decor.prefix().and_then(RawString::as_str).unwrap_or_default();
    let joined = format!("{carry}{old}");
    decor.set_prefix(joined);
    carry.clear();
}
