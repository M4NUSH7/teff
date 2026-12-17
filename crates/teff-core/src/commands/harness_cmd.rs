//! `/harness`: harness controls with value and origin, toggled for the session or saved to a file.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::config_menu::row_prompt;
use super::confirm::{self, Scope, TRUSTED_NOTE};
use super::menu::{applied, complain, is_live, menu_key, menu_row, open_menu, say};
use super::settings_first;
use super::{Command, CommandSpec};
use crate::config::layers::{self, Format};
use crate::config::rules;
use crate::config::schema::{Registry, Strict};
use crate::config::{self, Harness, Target, TeffHome};
use crate::engine::{CommandCx, harness_note};
use crate::protocol::{Event, Menu, MenuAct, MenuRow, RowMark};

pub const HARNESS_MENU: &str = "harness";

/// The rows, in menu order: the session controls, the prompt blocks, then the tuning keys.
const KEYS: [&str; 26] = [
    "harness.rtk",
    "harness.cut",
    "harness.read_trim",
    "harness.search_shape",
    "harness.stubs",
    "harness.compaction",
    "harness.memory_inject",
    "harness.prompt.output_rules",
    "harness.prompt.instructions",
    "harness.prompt.sot",
    "harness.prompt.skills_index",
    "harness.prompt.memory",
    "harness.prompt.turn_state",
    "plan.enforce",
    "plan.roles.orchestrator",
    "plan.roles.implementor",
    "plan.roles.worker",
    "plan.roles.reviewer",
    "plan.roles.utility",
    "judge.mode",
    "general.output_style",
    "context.shell_output_max",
    "context.compact_at",
    "context.compact_hard",
    "context.memory_budget",
    "context.stub_after_turns",
];

/// One row as the menu shows it.
struct Row {
    key: &'static str,
    /// The value in force, the session's toggle or pending edit included.
    value: Value,
    /// Where the value stands: for this session only, not saved yet, or as the files have it.
    state: State,
    locked: bool,
}

/// How the value in force relates to the files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Saved,
    Session,
    Pending,
}

// [SOT:harness:tui] The `/harness` panel: view, toggle for the session, save to the project or global file.
pub struct HarnessCommand {
    spec: CommandSpec,
    /// Edits of keys the session does not re-read live; shown until saved.
    pending: Mutex<BTreeMap<&'static str, Value>>,
}

impl Default for HarnessCommand {
    fn default() -> Self {
        Self {
            spec: CommandSpec::new("harness", "harness controls: view, toggle, save", "/harness"),
            pending: Mutex::new(BTreeMap::new()),
        }
    }
}

fn keys() -> impl Iterator<Item = &'static str> {
    KEYS.iter().copied()
}

/// One row as the screen shows it: the label, the value in words, the control, and notes before the key.
// [SOT:settings:words] The row of a harness key: label and value in words, the state of the value, the key in the help line.
fn row_of(r: &Row) -> MenuRow {
    let key = r.key;
    let name = row_label(key);
    let mut row = menu_row(key, vec![name.clone(), settings_first::value_text(key, &r.value)]);
    row.group = Some(group_of(key).to_string());
    row.dim = r.locked;
    if let Value::Bool(on) = r.value {
        row.mark = if on { RowMark::On } else { RowMark::Off };
    }
    row.control = settings_first::control_of(key, &r.value);
    row.prompt = row_prompt(key, &name, &r.value);
    let found = Registry::shared().get(key);
    row.changed = found
        .and_then(|k| k.default.as_ref())
        .and_then(|d| serde_json::to_value(d).ok())
        .is_some_and(|d| d != r.value);
    let mut notes: Vec<String> = found.map(|k| if k.help.is_empty() { k.doc.to_string() } else { k.help.clone() }).into_iter().collect();
    match r.state {
        State::Session => notes.push(format!("{} for this session only", settings_first::value_text(key, &r.value))),
        State::Pending => notes.push("not saved yet".to_string()),
        State::Saved => {}
    }
    if r.locked {
        notes.push("locked by your organisation".to_string());
    }
    row.help = Some(settings_first::help_line(&notes, key));
    row
}

/// The session value of a `[harness]` control.
fn control(h: &Harness, key: &str) -> Option<bool> {
    Some(match key.strip_prefix("harness.")? {
        "rtk" => h.rtk,
        "cut" => h.cut,
        "read_trim" => h.read_trim,
        "search_shape" => h.search_shape,
        "stubs" => h.stubs,
        "compaction" => h.compaction,
        "memory_inject" => h.memory_inject,
        "prompt.output_rules" => h.prompt.output_rules,
        "prompt.instructions" => h.prompt.instructions,
        "prompt.sot" => h.prompt.sot,
        "prompt.skills_index" => h.prompt.skills_index,
        "prompt.memory" => h.prompt.memory,
        "prompt.turn_state" => h.prompt.turn_state,
        _ => return None,
    })
}

fn set_control(h: &mut Harness, key: &str, on: bool) {
    let Some(name) = key.strip_prefix("harness.") else { return };
    match name {
        "rtk" => h.rtk = on,
        "cut" => h.cut = on,
        "read_trim" => h.read_trim = on,
        "search_shape" => h.search_shape = on,
        "stubs" => h.stubs = on,
        "compaction" => h.compaction = on,
        "memory_inject" => h.memory_inject = on,
        "prompt.output_rules" => h.prompt.output_rules = on,
        "prompt.instructions" => h.prompt.instructions = on,
        "prompt.sot" => h.prompt.sot = on,
        "prompt.skills_index" => h.prompt.skills_index = on,
        "prompt.memory" => h.prompt.memory = on,
        "prompt.turn_state" => h.prompt.turn_state = on,
        _ => {}
    }
}

fn home_of(cx: &CommandCx<'_>) -> Result<TeffHome, String> {
    // The project folder is `<home>/library/<name>-<id>/`.
    cx.folder()
        .parent()
        .and_then(Path::parent)
        .map(TeffHome::at)
        .ok_or_else(|| format!("no teff home above {}", cx.folder().display()))
}

/// The keys the global workflow file locks (`[policy].lock`).
fn global_locks(home: &TeffHome) -> Vec<String> {
    let (path, format) = layers::workflow_path(home.root());
    if format != Format::Toml {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(table) = text.parse::<toml::Table>() else { return Vec::new() };
    table
        .get("policy")
        .and_then(|p| p.get("lock"))
        .and_then(|l| l.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn is_locked(locks: &[String], key: &str) -> bool {
    Registry::shared().get(key).is_some_and(|d| d.strict != Strict::None)
        && locks.iter().any(|e| key == e || key.strip_prefix(e.as_str()).is_some_and(|r| r.starts_with('.')))
}

/// Whether `new` is looser than `current` for a locked key.
fn loosens(key: &str, current: &Value, new: &Value) -> bool {
    let Some(def) = Registry::shared().get(key) else { return true };
    // the lock rule of the config layers; a value that cannot be compared is refused
    layers::looser(def.strict, current, new).unwrap_or(true)
}

/// A value as shown in a cell and offered for editing: strings bare, everything else JSON.
fn cell(v: &Value) -> String {
    match v {
        Value::Null => "unset".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// What a harness key is called in a sentence: the controls by name, the rest by the setting label.
fn label(key: &str) -> String {
    match key {
        "harness.rtk" => "RTK".to_owned(),
        "harness.cut" => "Output cut".to_owned(),
        "harness.read_trim" => "Read trim".to_owned(),
        "harness.search_shape" => "Search shaping".to_owned(),
        "harness.stubs" => "Stubs".to_owned(),
        "harness.compaction" => "Compaction".to_owned(),
        "harness.memory_inject" => "Memory injection".to_owned(),
        _ => confirm::label(key),
    }
}

/// What a row is called on the screen.
pub(super) fn row_label(key: &str) -> String {
    match key.strip_prefix("plan.roles.") {
        Some(role) => format!("{} plans first", confirm::role(role)),
        None if key.starts_with("harness.") => label(key),
        None => settings_first::plain_name(key),
    }
}

/// The group a row sits under; the keys are listed in group order.
fn group_of(key: &str) -> &'static str {
    match key {
        "harness.rtk" | "harness.cut" | "harness.read_trim" | "harness.search_shape" | "harness.stubs" => "For every command",
        "harness.compaction" | "harness.memory_inject" => "What the model reads",
        _ if key.starts_with("harness.prompt.") => "What the model reads",
        _ if key.starts_with("plan.") || key.starts_with("judge.") => "Plan and judge",
        _ => "Context",
    }
}

fn say_status(cx: &CommandCx<'_>) {
    let text = harness_note(&cx.shared().harness.get()).unwrap_or_default();
    let _ = cx.events().try_send(Event::StatusNote { key: "harness".into(), text });
}

impl HarnessCommand {
    fn pending(&self) -> BTreeMap<&'static str, Value> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn rows(&self, cx: &CommandCx<'_>) -> Result<Vec<Row>, String> {
        let home = home_of(cx)?;
        let (settings, sources) = config::load_with_sources(&home, cx.project(), cx.library(), &cx.project().root)
            .map_err(|e| e.to_string())?;
        let leaves = config::leaves(&settings, &sources);
        let live = cx.shared().harness.get();
        let pending = self.pending();
        let locks = global_locks(&home);
        Ok(keys()
            .map(|key| {
                let file = leaves.iter().find(|l| l.key == key).map_or(Value::Null, |l| l.value.clone());
                let mut state = State::Saved;
                let value = match control(&live, key) {
                    Some(on) if file != Value::Bool(on) => {
                        state = State::Session;
                        Value::Bool(on)
                    }
                    Some(_) => file,
                    None => match pending.get(key) {
                        Some(v) => {
                            state = State::Pending;
                            v.clone()
                        }
                        None => file,
                    },
                };
                let locked = is_locked(&locks, key);
                Row { key, value, state, locked }
            })
            .collect())
    }

    fn open(&self, cx: &CommandCx<'_>, selected: Option<&str>) {
        let rows = match self.rows(cx) {
            Ok(rows) => rows,
            Err(e) => return complain(cx, &format!("cannot read the settings: {e}")),
        };
        let menu_rows = rows.iter().map(row_of).collect();
        open_menu(
            cx,
            HARNESS_MENU,
            Menu {
                menu: HARNESS_MENU.into(),
                title: "Harness".into(),
                columns: Vec::new(),
                rows: menu_rows,
                keys: vec![
                    menu_key("space", "toggle for this session"),
                    menu_key("enter", "change"),
                    menu_key("s", "save for this project"),
                    menu_key("S", "save for all projects"),
                    menu_key("esc", "close"),
                ],
                footer: Some("A change lasts for this session until you save it to a file".into()),
                selected: selected.map(String::from),
                ..Menu::default()
            },
        );
    }

    /// Sets `key` to `text` for the session (a control) or as a pending edit (any other key).
    fn change(&self, cx: &mut CommandCx<'_>, key: &'static str, text: &str) -> Result<String, String> {
        let typed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.into()));
        let typed = match rules::check(key, &typed) {
            Ok(()) => typed,
            Err(first) => {
                let as_text = Value::String(text.into());
                rules::check(key, &as_text).map_err(|_| first)?;
                as_text
            }
        };
        let rows = self.rows(cx)?;
        let row = rows.iter().find(|r| r.key == key).ok_or_else(|| format!("{key} is not a harness key"))?;
        if row.locked && loosens(key, &row.value, &typed) {
            return Err(format!("{key}: locked by global"));
        }
        if control(&cx.shared().harness.get(), key).is_some() {
            let on = typed.as_bool().ok_or_else(|| format!("{key} must be true or false"))?;
            let mut h = cx.shared().harness.get();
            set_control(&mut h, key, on);
            cx.shared().harness.set(h);
            say_status(cx);
            return Ok(confirm::toggled(&label(key), on, Scope::Session));
        }
        let shown = cell(&typed);
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).insert(key, typed);
        Ok(format!(
            "Set {} to {shown} (held until the next session; s saves it to the project, S to your user file)",
            label(key)
        ))
    }

    fn save(&self, cx: &mut CommandCx<'_>, key: &'static str, target: Target) -> Result<(), String> {
        let rows = self.rows(cx)?;
        let row = rows.iter().find(|r| r.key == key).ok_or_else(|| format!("{key} is not a harness key"))?;
        let text = cell(&row.value);
        let home = home_of(cx)?;
        config::set(&home, cx.project(), key, &text, target).map_err(|e| e.to_string())?;
        self.pending.lock().unwrap_or_else(|p| p.into_inner()).remove(key);
        let scope = Scope::from(target);
        let sentence = match row.value {
            Value::Bool(on) => confirm::toggled(&label(key), on, scope),
            _ => confirm::saved(&label(key), &settings_first::value_text(key, &row.value), scope, !is_live(key)),
        };
        say(cx, &sentence);
        if target == Target::Project && config::is_trusted_surface(key) {
            say(cx, TRUSTED_NOTE);
        }
        applied(cx);
        Ok(())
    }
}

impl Command for HarnessCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            say_status(cx);
            self.open(cx, None);
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(key) = act.row.as_deref().and_then(|r| keys().find(|k| *k == r)) else { return };
            let done = match act.key.as_str() {
                "space" => match self.rows(cx) {
                    Ok(rows) => match rows.iter().find(|r| r.key == key).map(|r| &r.value) {
                        Some(Value::Bool(on)) => self.change(cx, key, &(!on).to_string()).map(|n| say(cx, &n)),
                        _ => Err(format!("{key} is not a toggle; press enter to edit it")),
                    },
                    Err(e) => Err(e),
                },
                "enter" => match act.input.as_deref() {
                    Some(value) => self.change(cx, key, value.trim()).map(|n| say(cx, &n)),
                    None => return,
                },
                "s" => self.save(cx, key, Target::Project),
                "S" => self.save(cx, key, Target::Global),
                _ => return,
            };
            if let Err(e) = done {
                complain(cx, &e);
            }
            self.open(cx, Some(key));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_lock_at_a_middle_rank_refuses_looser_and_accepts_stricter() {
        let key = "judge.mode";
        let (locked, text) = (Value::from("auto"), |v: &str| Value::from(v));
        assert!(loosens(key, &locked, &text("remote")), "remote is looser than auto");
        assert!(!loosens(key, &locked, &text("off")), "off is stricter than auto");
        assert!(!loosens(key, &locked, &text("auto")), "the same value loosens nothing");
        assert!(loosens(key, &locked, &text("sideways")), "an unlisted value cannot be compared and is refused");
    }
}
