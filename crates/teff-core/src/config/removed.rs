//! The sixteen workflow keys that moved or went away: how a load refuses them and how a file is rewritten.

use std::path::Path;

use toml_edit::{ArrayOfTables, Decor, DocumentMut, Item, RawString, Table, TableLike, Value};

use super::ConfigError;

/// One removed key: where it was, where it went (if anywhere) and one line on what to do instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removed {
    /// The key as `workflow.toml` knew it; a `*` segment is one name (an agent type).
    pub key: &'static str,
    /// The registry key that replaces it; `None` when nothing does.
    pub to: Option<&'static str>,
    /// What to do instead; empty when `to` says it all.
    pub note: &'static str,
}

/// A key `rewrite` moved, or kept where the target already had a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// The concrete old key (`workflow.cache.anthropic.ttl`).
    pub from: String,
    /// The key it went to, or already held a value at.
    pub to: String,
}

/// A key `rewrite` removed with no replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The concrete old key (`workflow.deviation.stop_after`).
    pub key: String,
    /// The note of its `TABLE` entry.
    pub note: String,
}

/// The result of `rewrite`: both new texts and what happened to each removed key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub workflow: String,
    pub config: String,
    pub moved: Vec<Moved>,
    pub dropped: Vec<Dropped>,
    /// Keys whose target already held a value: the existing value stays.
    pub kept: Vec<Moved>,
}

const DEVIATION: &str = "set deviation in the agent file";
const CACHE: &str = "the value now applies to every agent type";

// [SOT:config:removed-keys] `TABLE`, `check`, `rewrite`: the sixteen removed keys and what refuses or rewrites them.
pub const TABLE: &[Removed] = &[
    Removed { key: "workflow.output_style", to: Some("general.output_style"), note: "" },
    Removed { key: "workflow.budget.on_limit", to: None, note: "the run pauses at the limit" },
    Removed { key: "workflow.hooks.event", to: Some("hooks.event"), note: "" },
    Removed { key: "workflow.hooks.match", to: Some("hooks.match"), note: "" },
    Removed { key: "workflow.hooks.run", to: Some("hooks.run"), note: "" },
    Removed { key: "workflow.hooks.timeout_ms", to: Some("hooks.timeout_ms"), note: "" },
    Removed { key: "workflow.hooks.fail_closed", to: Some("hooks.fail_closed"), note: "" },
    Removed { key: "workflow.cache.*.enabled", to: Some("cache.enabled"), note: CACHE },
    Removed { key: "workflow.cache.*.ttl", to: Some("cache.ttl"), note: CACHE },
    Removed { key: "workflow.cache.*.breakpoints", to: Some("cache.breakpoints"), note: CACHE },
    Removed { key: "workflow.cache.*.min_prefix_tokens", to: Some("cache.min_prefix_tokens"), note: CACHE },
    Removed { key: "workflow.subagents.max", to: Some("subagents.max"), note: "" },
    Removed { key: "workflow.deviation.require_reason", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.on_unapproved", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.stop_after", to: None, note: DEVIATION },
    Removed { key: "workflow.deviation.main_contract", to: None, note: DEVIATION },
];

// [SOT:config:removed-enforced] Whether a load refuses the removed keys; off until the last reader of one is gone.
pub const ENFORCED: bool = false;

/// The entry for a concrete key (`*` matches one segment), if it is one of the sixteen.
pub fn find(key: &str) -> Option<&'static Removed> {
    TABLE.iter().find(|e| super::schema::path_matches(e.key, key))
}

/// `Ok` when `enforce` is false; else the first removed key of the file `text` is refused with its position.
pub fn check(file: &Path, text: &str, enforce: bool) -> Result<(), ConfigError> {
    if !enforce || file.file_name().is_none_or(|n| n != "workflow.toml") {
        return Ok(());
    }
    // A text that does not parse is the caller's error to report.
    let Ok(doc) = toml_edit::Document::parse(text) else {
        return Ok(());
    };
    let mut hit = None;
    first_hit(doc.as_table(), "workflow", &mut hit);
    let Some((offset, key, entry)) = hit else {
        return Ok(());
    };
    let at = super::workflow::span_at(text, offset);
    Err(ConfigError::Removed {
        file: file.to_path_buf(),
        line: at.line,
        col: at.col,
        key,
        to: entry.to.map(str::to_string),
        note: entry.note.to_string(),
    })
}

/// Both files with every removed key moved, dropped or kept, comments and order intact.
pub fn rewrite(workflow: &str, config: &str) -> Result<Rewrite, String> {
    let mut source: DocumentMut = workflow.parse().map_err(|e: toml_edit::TomlError| format!("workflow.toml: {e}"))?;
    let mut target: DocumentMut = config.parse().map_err(|e: toml_edit::TomlError| format!("config.toml: {e}"))?;
    // A config of comments only keeps them above what arrives.
    if target.is_empty() {
        let head = target.trailing().as_str().unwrap_or_default().to_string();
        target.as_table_mut().decor_mut().set_prefix(head);
        target.set_trailing("");
    }
    let mut run = Run {
        config: target,
        blank: config.trim().is_empty(),
        moved: Vec::new(),
        dropped: Vec::new(),
        kept: Vec::new(),
    };
    let mut orphans = String::new();
    run.strip(source.as_table_mut(), "workflow", &mut orphans)?;
    let untouched = run.moved.is_empty() && run.dropped.is_empty() && run.kept.is_empty();
    if !orphans.is_empty() {
        orphans.push_str(source.trailing().as_str().unwrap_or_default());
        source.set_trailing(orphans);
    }
    Ok(Rewrite {
        workflow: if untouched { workflow.to_string() } else { source.to_string() },
        config: if run.moved.is_empty() { config.to_string() } else { run.config.to_string() },
        moved: run.moved,
        dropped: run.dropped,
        kept: run.kept,
    })
}

/// The path of the hook entries, whose entries move whole.
const HOOKS: &str = "workflow.hooks";

/// The key-span start, concrete key and entry of a removed key found by `check`.
type Hit = (usize, String, &'static Removed);

/// Keeps in `best` the removed key that comes first in the file.
fn first_hit(table: &dyn TableLike, prefix: &str, best: &mut Option<Hit>) {
    for (k, item) in table.iter() {
        let path = super::merge::join(prefix, k);
        if let Some(entry) = find(&path)
            && let Some(range) = table.get_key_value(k).and_then(|(key, _)| key.span())
            && best.as_ref().is_none_or(|(at, ..)| range.start < *at)
        {
            *best = Some((range.start, path.clone(), entry));
        }
        match item {
            Item::Table(inner) => first_hit(inner, &path, best),
            Item::Value(Value::InlineTable(inner)) => first_hit(inner, &path, best),
            Item::ArrayOfTables(entries) => {
                for inner in entries.iter() {
                    first_hit(inner, &path, best);
                }
            }
            Item::Value(Value::Array(entries)) if path == HOOKS => {
                for inner in entries.iter().filter_map(Value::as_inline_table) {
                    first_hit(inner, &path, best);
                }
            }
            _ => {}
        }
    }
}

/// The state of one `rewrite`: the config document being filled and what happened to each key.
struct Run {
    config: DocumentMut,
    blank: bool,
    moved: Vec<Moved>,
    dropped: Vec<Dropped>,
    kept: Vec<Moved>,
}

impl Run {
    /// Takes every removed key out of `table`; `carry` holds comments waiting for the next item that stays.
    fn strip(&mut self, table: &mut dyn TableLike, prefix: &str, carry: &mut String) -> Result<(), String> {
        let keys: Vec<String> = table.iter().map(|(k, _)| k.to_string()).collect();
        for k in keys {
            let path = super::merge::join(prefix, &k);
            if path == HOOKS && self.hooks(table, &k, carry)? {
                continue;
            }
            if let Some(entry) = find(&path) {
                self.take(table, &k, path, entry, carry)?;
                continue;
            }
            let Some((mut key, item)) = table.get_key_value_mut(&k) else {
                continue;
            };
            match item {
                Item::Table(inner) if !inner.is_implicit() && !inner.is_dotted() => {
                    if self.section(inner, &path, carry)? {
                        table.remove(&k);
                    }
                }
                // No header of its own: the waiting comments go to its first key or sub-table.
                Item::Table(inner) => {
                    let had = !inner.is_empty();
                    self.strip(inner, &path, carry)?;
                    if had && inner.is_empty() {
                        table.remove(&k);
                    }
                }
                Item::Value(Value::InlineTable(inner)) => {
                    let had = !inner.is_empty();
                    let mut orphans = String::new();
                    self.strip(inner, &path, &mut orphans)?;
                    if had && inner.is_empty() {
                        carry.push_str(&comments(key.leaf_decor_mut().prefix()));
                        carry.push_str(&comments(inner.decor().suffix()));
                        carry.push_str(&orphans);
                        table.remove(&k);
                    } else {
                        prepend(key.leaf_decor_mut(), carry);
                        carry.push_str(&orphans);
                    }
                }
                Item::ArrayOfTables(entries) => {
                    let mut emptied = Vec::new();
                    for inner in entries.iter_mut() {
                        emptied.push(self.section(inner, &path, carry)?);
                    }
                    let mut emptied = emptied.into_iter();
                    entries.retain(|_| !emptied.next().unwrap_or_default());
                    if entries.is_empty() {
                        table.remove(&k);
                    }
                }
                _ => prepend(key.leaf_decor_mut(), carry),
            }
        }
        Ok(())
    }

    /// Strips a table with a header; true when that left it empty and its comments moved to `carry`.
    fn section(&mut self, table: &mut Table, path: &str, carry: &mut String) -> Result<bool, String> {
        let had = !table.is_empty();
        let mut orphans = String::new();
        self.strip(table, path, &mut orphans)?;
        let emptied = had && table.is_empty();
        if emptied {
            carry.push_str(&comments(table.decor().prefix()));
            carry.push_str(&comments(table.decor().suffix()));
        } else {
            prepend(table.decor_mut(), carry);
        }
        carry.push_str(&orphans);
        Ok(emptied)
    }

    /// Removes one removed key and moves, keeps or drops its value.
    fn take(&mut self, table: &mut dyn TableLike, k: &str, path: String, entry: &Removed, carry: &mut String) -> Result<(), String> {
        if let Some((key, _)) = table.get_key_value(k) {
            carry.push_str(&comments(key.leaf_decor().prefix()));
        }
        let Some(item) = table.remove(k) else {
            return Ok(());
        };
        let value = item.into_value().map_err(|_| format!("workflow.toml: {path} is not a value"))?;
        let Some(to) = entry.to else {
            carry.push_str(&comments(value.decor().suffix()));
            self.dropped.push(Dropped { key: path, note: entry.note.to_string() });
            return Ok(());
        };
        let segs: Vec<&str> = to.split('.').collect();
        if holds(self.config.as_table(), &segs) {
            carry.push_str(&comments(value.decor().suffix()));
            self.kept.push(Moved { from: path, to: to.to_string() });
        } else {
            put(self.config.as_table_mut(), &segs, value).map_err(|e| format!("config.toml: {e}"))?;
            self.moved.push(Moved { from: path, to: to.to_string() });
        }
        Ok(())
    }

    /// Appends each hook entry holding a removed key to the config's `[[hooks]]`; false when there is none.
    fn hooks(&mut self, table: &mut dyn TableLike, k: &str, carry: &mut String) -> Result<bool, String> {
        let Some(item) = table.get(k) else {
            return Ok(false);
        };
        let entries = hook_entries(item.clone());
        if !entries.iter().any(|e| e.iter().any(|(f, _)| find(&super::merge::join(HOOKS, f)).is_some())) {
            return Ok(false);
        }
        // The inline forms carry their comments on the key and the array, not on an entry.
        if let Some(value) = item.as_value() {
            if let Some((key, _)) = table.get_key_value(k) {
                carry.push_str(&comments(key.leaf_decor().prefix()));
            }
            if let Some(array) = value.as_array() {
                for element in array.iter() {
                    carry.push_str(&comments(element.decor().prefix()));
                    carry.push_str(&comments(element.decor().suffix()));
                }
                carry.push_str(&comments(Some(array.trailing())));
            }
            carry.push_str(&comments(value.decor().suffix()));
        }
        table.remove(k);
        let target = self
            .config
            .entry("hooks")
            .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
            .as_array_of_tables_mut()
            .ok_or("config.toml: `hooks` is not a [[hooks]] list")?;
        let mut stays = ArrayOfTables::new();
        for mut entry in entries {
            let before = self.moved.len();
            for (field, _) in entry.iter() {
                let from = super::merge::join(HOOKS, field);
                if let Some(to) = find(&from).and_then(|e| e.to) {
                    self.moved.push(Moved { from, to: to.to_string() });
                }
            }
            if self.moved.len() == before {
                stays.push(entry);
                continue;
            }
            // The position belongs to the old document; without one the entry follows what precedes it.
            entry.set_position(None);
            entry.set_implicit(false);
            entry.set_dotted(false);
            let prefix = entry.decor().prefix().and_then(RawString::as_str).unwrap_or_default();
            if (!self.blank || !target.is_empty()) && !prefix.starts_with('\n') {
                let spaced = format!("\n{prefix}");
                entry.decor_mut().set_prefix(spaced);
            }
            target.push(entry);
        }
        if !stays.is_empty() {
            table.insert(k, Item::ArrayOfTables(stays));
        }
        Ok(true)
    }
}

/// The entries of `hooks` in any of its forms: `[[hooks]]`, `[hooks]` or an inline value.
fn hook_entries(item: Item) -> Vec<Table> {
    match item.into_array_of_tables() {
        Ok(entries) => entries.iter().cloned().collect(),
        Err(item) => item.into_table().into_iter().collect(),
    }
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

/// Whether `table` already has something at the path `segs`.
fn holds(table: &dyn TableLike, segs: &[&str]) -> bool {
    let Some((first, rest)) = segs.split_first() else {
        return false;
    };
    table.get(first).is_some_and(|item| rest.is_empty() || item.as_table_like().is_some_and(|t| holds(t, rest)))
}

/// Writes `value` at the path `segs`, the table shape `config::edit::set` writes.
fn put(table: &mut dyn TableLike, segs: &[&str], mut value: Value) -> Result<(), String> {
    let (first, rest) = segs.split_first().ok_or("empty key")?;
    if rest.is_empty() {
        if let Some(item) = table.get_mut(first) {
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(value);
        } else {
            table.insert(first, Item::Value(value));
        }
        return Ok(());
    }
    let item = table.entry(first).or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    let inner = item.as_table_like_mut().ok_or_else(|| format!("`{first}` is not a table"))?;
    put(inner, rest, value)
}
