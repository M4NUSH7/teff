//! The one settings screen: the tabs, the rows of a group, the Changed tab, the effort slider and the words of values.

use std::path::Path;

use serde_json::Value;

use super::config_menu::{file_only, row_prompt};
use super::confirm::{self, Scope};
use super::controls;
use super::menu::{applied, complain, menu_row, say};
use super::settings_groups::{EFFORT, GROUPS, Group};
use super::settings_index::{self, CATEGORIES};
use super::settings_units;
use crate::config::layers::{self, Format};
use crate::config::rules::{self, ValueKind};
use crate::config::schema::{Key, Registry};
use crate::config::{self, Leaf, Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::{Control, ControlKind, ControlStop, MenuPrompt, MenuRow, MenuTab, RowMark};

/// The menu id of the settings screen.
pub const FIRST_MENU: &str = "settings";
/// The tab after the six groups.
pub const CHANGED: &str = "Changed";

/// The five keys the effort slider writes.
pub const EFFORT_KEYS: [&str; 5] = [
    "workflow.effort.orchestrator",
    "workflow.effort.implementor",
    "workflow.effort.worker",
    "workflow.effort.reviewer",
    "workflow.effort.utility",
];
/// The effort levels the slider offers; `auto` writes no keys.
const LEVELS: [&str; 4] = ["auto", "low", "medium", "high"];
pub const EFFORT_HELP: &str ="How hard the models think; auto keeps the shipped level of each role";
/// The key a save from a control or an editor sends.
const SAVE_KEY: &str = "enter";

/// The stored words and what a row shows for them: (key, stored, shown).
const WORDS: &[(&str, &str, &str)] = &[
    ("workflow.git.commit", "per_task", "each task"),
    ("workflow.git.commit", "per_plan", "each plan"),
    ("workflow.git.commit", "manual", "never"),
    ("workflow.git.ship", "merge-no-ff", "merge commit"),
];

/// One tab per group, then Changed; each runs `/settings {group}`.
pub fn tabs() -> Vec<MenuTab> {
    GROUPS
        .iter()
        .map(|g| g.name)
        .chain([CHANGED])
        .map(|name| MenuTab { label: name.to_string(), run: format!("settings {}", name.to_lowercase()) })
        .collect()
}

/// The tab a word names, any case.
pub fn tab_of(word: &str) -> Option<usize> {
    GROUPS.iter().map(|g| g.name).chain([CHANGED]).position(|name| name.eq_ignore_ascii_case(word))
}

/// The rows of one group, in table order.
pub fn group_rows(group: &Group, leaves: &[Leaf]) -> Vec<MenuRow> {
    group.rows.iter().filter_map(|r| row_of(r.name, r.key, leaves, false)).collect()
}

/// The row of a group entry: the effort slider, or the setting `key` when it is among `leaves`.
pub fn row_of(name: &str, key: &str, leaves: &[Leaf], hint: bool) -> Option<MenuRow> {
    if key == EFFORT {
        return Some(effort_row(name, leaves));
    }
    leaves.iter().find(|l| l.key == key).map(|l| setting_row(name, l, hint))
}

/// The plain name of a key: its name in the groups, else its title.
pub fn plain_name(key: &str) -> String {
    let named = GROUPS.iter().flat_map(|g| g.rows.iter()).find(|r| r.key == key);
    named.map_or_else(|| settings_index::title(key), |r| r.name.to_string())
}

/// Every setting that differs from its default, effort as one row, in index order.
pub fn changed_rows(leaves: &[Leaf]) -> Vec<MenuRow> {
    let mut found: Vec<(Option<usize>, MenuRow)> = leaves
        .iter()
        .map(|l| (l, setting_row(&plain_name(&l.key), l, false)))
        .filter(|(_, row)| row.changed)
        .map(|(l, row)| (CATEGORIES.iter().position(|c| *c == settings_index::category_of(&l.key)), row))
        .collect();
    if effort_word(leaves) != "auto" {
        found.push((CATEGORIES.iter().position(|c| *c == "models"), effort_row("Effort", leaves)));
    }
    found.sort_by(|a, b| (a.0, &a.1.key).cmp(&(b.0, &b.1.key)));
    found.into_iter().map(|(_, row)| row).collect()
}

/// One setting as a row: its name, its value in words, its control and its editor; `hint` carries the key.
pub fn setting_row(name: &str, leaf: &Leaf, hint: bool) -> MenuRow {
    let key = leaf.key.as_str();
    let found = Registry::shared().get(key);
    let mut row = menu_row(key, vec![name.to_string(), value_text(key, &leaf.value)]);
    row.hint = hint.then(|| key.to_string());
    row.help = found.map(help_of).filter(|h| !h.is_empty());
    if let Some(file) = file_only(key) {
        row.cells[1] = format!("set in {}", file.file.name());
        row.dim = true;
        return row;
    }
    row.changed = differs(found, leaf);
    if matches!(rules::rule(key).map(|r| r.kind), Some(ValueKind::Bool)) {
        row.mark = match leaf.value.as_bool() {
            Some(true) => RowMark::On,
            Some(false) => RowMark::Off,
            None => RowMark::None,
        };
    }
    let value = as_toml(&leaf.value);
    row.control = found.and_then(|k| controls::for_key(k, value.as_ref())).map(|c| in_words(key, c));
    row.prompt = row_prompt(key, name, &leaf.value);
    row
}

/// The registry's help line of a key, else its doc.
fn help_of(key: &Key) -> String {
    if key.help.is_empty() { key.doc.to_string() } else { key.help.clone() }
}

fn as_toml(value: &Value) -> Option<toml::Value> {
    if value.is_null() { None } else { serde_json::from_value(value.clone()).ok() }
}

/// Whether a file or the session set a value other than the shipped default.
fn differs(found: Option<&Key>, leaf: &Leaf) -> bool {
    if leaf.source == "default" {
        return false;
    }
    let default = found.and_then(|k| k.default.as_ref()).and_then(|d| serde_json::to_value(d).ok());
    match default {
        Some(d) => !same(&d, &leaf.value),
        None => !leaf.value.is_null(),
    }
}

/// Equal values; numbers by their value, so 3 and 3.0 agree.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(p), Some(q)) => (p - q).abs() <= 1e-9 * p.abs().max(q.abs()).max(1.0),
            _ => x == y,
        },
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

/// What a row shows for a stored value: words for the commit and ship words, on and off, units, model names.
pub fn value_text(key: &str, value: &Value) -> String {
    let kind = rules::rule(key).map(|r| r.kind);
    match (kind, value) {
        (_, Value::Null) => "unset".to_string(),
        (Some(ValueKind::Bool), Value::Bool(on)) => String::from(if *on { "on" } else { "off" }),
        (Some(ValueKind::Model | ValueKind::ModelList), v) => models_text(v),
        (Some(ValueKind::Int { .. }), Value::Number(n)) if key.ends_with("_ms") => {
            n.as_u64().map_or_else(|| settings_units::human(key, value), ms_text)
        }
        _ => {
            let human = settings_units::human(key, value);
            shown_word(key, &human).map_or(human, str::to_string)
        }
    }
}

/// A model list as a cell: the names in order, `unset` when empty.
fn models_text(value: &Value) -> String {
    let names: Vec<&str> = match value {
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        Value::String(name) => vec![name.as_str()],
        _ => Vec::new(),
    };
    if names.is_empty() { "unset".to_string() } else { names.join(", ") }
}

/// Milliseconds in the largest unit that divides them, else seconds with one decimal.
fn ms_text(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms.is_multiple_of(60_000) {
        format!("{} min", ms / 60_000)
    } else if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else if ms.is_multiple_of(100) {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        format!("{ms} ms")
    }
}

fn shown_word(key: &str, stored: &str) -> Option<&'static str> {
    WORDS.iter().find(|(k, s, _)| *k == key && *s == stored).map(|(_, _, shown)| *shown)
}

/// The control with the words of its stops in place of the stored ones.
fn in_words(key: &str, mut control: Control) -> Control {
    for stop in &mut control.stops {
        if let Some(shown) = shown_word(key, &stop.value) {
            stop.label = shown.to_string();
        }
    }
    control
}

/// The stored value of the text a row sent: a word of the table, or `on` and `off` for a switch.
pub fn stored(key: &str, text: &str) -> String {
    let text = text.trim();
    if let Some((_, stored, _)) = WORDS.iter().find(|(k, _, shown)| *k == key && *shown == text) {
        return (*stored).to_string();
    }
    if matches!(rules::rule(key).map(|r| r.kind), Some(ValueKind::Bool)) {
        match text {
            "on" => return "true".to_string(),
            "off" => return "false".to_string(),
            _ => {}
        }
    }
    text.to_string()
}

fn shipped(key: &str) -> Option<&'static str> {
    Registry::shared().get(key)?.default.as_ref()?.as_str()
}

fn value_of<'a>(leaves: &'a [Leaf], key: &str) -> Option<&'a Value> {
    leaves.iter().find(|l| l.key == key).map(|l| &l.value)
}

/// `auto` at the shipped defaults, the shared level when the five agree, else `custom`.
pub fn effort_word(leaves: &[Leaf]) -> String {
    let values: Vec<Option<&str>> = EFFORT_KEYS.iter().map(|k| value_of(leaves, k).and_then(Value::as_str)).collect();
    if EFFORT_KEYS.iter().zip(&values).all(|(k, v)| *v == shipped(k)) {
        return "auto".to_string();
    }
    match values.first().copied().flatten() {
        Some(level) if LEVELS.contains(&level) && values.iter().all(|v| *v == Some(level)) => level.to_string(),
        _ => "custom".to_string(),
    }
}

/// The effort slider over the five effort keys.
pub fn effort_row(name: &str, leaves: &[Leaf]) -> MenuRow {
    let word = effort_word(leaves);
    let mut row = menu_row(EFFORT, vec![name.to_string(), word.clone()]);
    row.help = Some(EFFORT_HELP.to_string());
    row.changed = word != "auto";
    row.control = Some(Control {
        kind: ControlKind::Slider,
        stops: LEVELS.iter().map(|l| ControlStop { value: (*l).to_string(), label: (*l).to_string() }).collect(),
        current: LEVELS.iter().position(|l| *l == word.as_str()),
        recommended: Some(0),
        typed: false,
        key: SAVE_KEY.to_string(),
    });
    row.prompt = Some(MenuPrompt {
        label: name.to_string(),
        initial: word,
        secret: false,
        choices: LEVELS.iter().map(|l| (*l).to_string()).collect(),
    });
    row
}

fn scope(target: Target) -> Scope {
    match target {
        Target::Project => Scope::Project,
        Target::Global => Scope::User,
    }
}

/// Writes `level` to every effort key, or removes them all for `auto`.
pub fn set_effort(cx: &mut CommandCx<'_>, home: &TeffHome, level: &str, target: Target) {
    if !LEVELS.contains(&level) {
        return complain(cx, &format!("effort must be one of {}", LEVELS.join("|")));
    }
    let written = if level == "auto" {
        remove_keys(home, &cx.project().root, target)
    } else {
        EFFORT_KEYS.iter().try_for_each(|key| {
            config::set(home, cx.project(), key, level, target).map(|_| ()).map_err(|e| e.to_string())
        })
    };
    match written {
        Ok(()) => {
            say(cx, &confirm::set("Effort", level, scope(target)));
            applied(cx);
        }
        Err(e) => complain(cx, &e),
    }
}

/// Removes the effort keys from the workflow file `target` names; a missing file holds none.
fn remove_keys(home: &TeffHome, root: &Path, target: Target) -> Result<(), String> {
    let dir = match target {
        Target::Global => home.root().to_path_buf(),
        Target::Project => root.join(".teff"),
    };
    let (path, format) = layers::workflow_path(&dir);
    if !path.exists() {
        return Ok(());
    }
    let failed = |e: String| format!("{}: {e}", path.display());
    let text = std::fs::read_to_string(&path).map_err(|e| failed(e.to_string()))?;
    let names = EFFORT_KEYS.iter().filter_map(|k| k.strip_prefix("workflow.effort."));
    let out = match format {
        Format::Toml => {
            let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| failed(e.to_string()))?;
            if let Some(table) = doc.get_mut("effort").and_then(|item| item.as_table_like_mut()) {
                for name in names {
                    table.remove(name);
                }
            }
            doc.to_string()
        }
        Format::Json => {
            let mut doc: Value = serde_json::from_str(&text).map_err(|e| failed(e.to_string()))?;
            if let Some(table) = doc.get_mut("effort").and_then(Value::as_object_mut) {
                for name in names {
                    table.remove(name);
                }
            }
            format!("{doc:#}\n")
        }
    };
    std::fs::write(&path, out).map_err(|e| failed(e.to_string()))
}
