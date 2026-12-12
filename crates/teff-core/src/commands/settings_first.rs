//! The first `/settings` view: twelve controls, two of them model pickers, and one key to the advanced view.

use std::path::Path;

use serde_json::Value;

use super::confirm::{self, Scope};
use super::menu::{applied, complain, menu_key, menu_row, open_menu, say};
use super::settings_decisions::{self, Purpose, SourceAsk, Toggle};
use super::settings_index;
use super::settings_units;
use crate::config::layers::{self, Format};
use crate::config::rules::{self, ValueKind};
use crate::config::schema::Registry;
use crate::config::{self, Leaf, Target, TeffHome};
use crate::engine::CommandCx;
use crate::judge_source::SourceState;
use crate::judge_transport::Source;
use crate::protocol::{Menu, MenuAct, MenuPrompt};

/// The menu id of the first view; the advanced view keeps `config`.
pub const FIRST_MENU: &str = "settings";

/// One row of the first view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    /// The row key and the id the controls are listed by.
    pub id: &'static str,
    pub title: &'static str,
    /// The registry keys the control reads and writes; five for effort, one for the rest.
    pub keys: &'static [&'static str],
}

/// What the first view asks of the screen after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Advanced,
}

/// The effort levels the effort row offers; `auto` writes no keys.
const LEVELS: [&str; 4] = ["auto", "low", "medium", "high"];
/// The stored commit words and what the commit row shows for them.
const COMMIT_WORDS: [(&str, &str); 3] = [("per_task", "each task"), ("per_plan", "each plan"), ("manual", "never")];
const ONE_SOURCE: &str = "only one source is configured";
const EFFORT_HELP: &str = "How hard the models think; auto keeps the shipped level of each role";

const fn control(id: &'static str, title: &'static str, keys: &'static [&'static str]) -> Control {
    Control { id, title, keys }
}

// [SOT:settings:first-view] `controls` lists the twelve rows of the first view, in order.
pub fn controls() -> [Control; 12] {
    [
        control("profile", "Profile", &["workflow.profile"]),
        control("lead", "Lead model", &["workflow.roles.default"]),
        control("worker", "Worker model", &["workflow.roles.worker"]),
        control(
            "effort",
            "Effort",
            &[
                "workflow.effort.orchestrator",
                "workflow.effort.implementor",
                "workflow.effort.worker",
                "workflow.effort.reviewer",
                "workflow.effort.utility",
            ],
        ),
        control("budget", "Run budget", &["workflow.budget.session_usd"]),
        control("decisions", "Decisions", &["judge.mode"]),
        control("source", "Decision source", &["judge.source"]),
        control("memory", "Memory", &["memory.mode"]),
        control("process", "Process", &["workflow.preset"]),
        control("commit", "Commit at checkpoints", &["workflow.git.commit"]),
        control("style", "Output style", &["general.output_style"]),
        control("screen", "Screen", &["general.screen"]),
    ]
}

/// Draws the first view with `selected` under the cursor.
pub fn open(cx: &CommandCx<'_>, home: &TeffHome, launch: &Path, selected: Option<&str>) {
    let leaves = match config::load_with_sources(home, cx.project(), cx.library(), launch) {
        Ok((settings, sources)) => config::leaves(&settings, &sources),
        Err(e) => return complain(cx, &format!("cannot read the settings: {e}")),
    };
    let rows = controls()
        .iter()
        .map(|c| {
            let (value, prompt, note) = face(cx, home, c, &leaves);
            let mut row = menu_row(c.id, vec![c.title.to_string(), value, note.unwrap_or_else(|| help(c))]);
            row.prompt = prompt;
            row
        })
        .collect();
    open_menu(
        cx,
        "config",
        Menu {
            menu: FIRST_MENU.into(),
            title: "Settings".into(),
            columns: vec!["setting".into(), "value".into(), "about".into()],
            rows,
            keys: vec![menu_key("enter", "change"), menu_key("a", "advanced"), menu_key("esc", "close")],
            selected: Some(selected.unwrap_or("profile").to_string()),
            ..Menu::default()
        },
    );
}

/// Handles a key of the first view: a pick, a typed value, Enter on a model row, or `a` for the advanced view.
pub fn act(act: &MenuAct, cx: &mut CommandCx<'_>, home: &TeffHome, launch: &Path, target: Option<Target>) -> Next {
    if act.key == "a" {
        return Next::Advanced;
    }
    // any other key leaves the view as it is: a redraw on `esc` would reopen it
    if act.key != "enter" {
        return Next::Stay;
    }
    if let Some(asked) = act.row.as_deref().and_then(|row| row.strip_prefix("consent:")) {
        if let Some(text) = act.input.as_deref() {
            reply(cx, home, launch, asked, text.trim() == "yes", target.unwrap_or(Target::Global));
        }
        return Next::Stay;
    }
    let Some(control) = controls().into_iter().find(|c| Some(c.id) == act.row.as_deref()) else {
        return Next::Stay;
    };
    let target = target.unwrap_or(Target::Global);
    let input = act.input.as_deref().map(str::trim);
    match (control.id, input) {
        // a consent question replaces the view until it is answered or closed
        ("decisions", _) => {
            if decide(cx, home, launch, target) {
                return Next::Stay;
            }
        }
        ("effort", Some(level)) => set_effort(cx, home, control.keys, level, target),
        ("source", Some(_)) if !both_sources(cx) => say(cx, ONE_SOURCE),
        ("source", Some(name)) => {
            if choose_source(cx, home, name, target) {
                return Next::Stay;
            }
        }
        (_, Some(text)) => {
            if let Some(key) = control.keys.first() {
                put(cx, home, key, text, target);
            }
        }
        (_, None) => {}
    }
    open(cx, home, launch, Some(control.id));
    Next::Stay
}

/// A row's value cell, its editor, and a note that replaces the help text.
fn face(cx: &CommandCx<'_>, home: &TeffHome, c: &Control, leaves: &[Leaf]) -> (String, Option<MenuPrompt>, Option<String>) {
    let Some(&key) = c.keys.first() else {
        return (String::new(), None, None);
    };
    match c.id {
        "lead" | "worker" => (models_text(value_of(leaves, key)), None, None),
        "effort" => {
            let word = effort_word(c.keys, leaves);
            (word.clone(), Some(prompt(c.title, word, &LEVELS)), None)
        }
        "budget" => {
            let shown = text_of(key, value_of(leaves, key));
            (shown.clone(), Some(prompt(c.title, shown, &[])), None)
        }
        "commit" => {
            let stored = text_of(key, value_of(leaves, key));
            let word = commit_word(&stored).to_string();
            let words = COMMIT_WORDS.map(|(_, shown)| shown);
            (word.clone(), Some(prompt(c.title, word, &words)), None)
        }
        "decisions" => {
            let note = format!("{}; {}", help(c), settings_decisions::agreed_line(cx));
            (text_of(key, value_of(leaves, key)), None, Some(note))
        }
        "source" if !both_sources(cx) => (source_in_use(cx), None, Some(ONE_SOURCE.to_string())),
        _ => {
            let value = match c.id {
                "process" => preset(cx, home),
                _ => text_of(key, value_of(leaves, key)),
            };
            let choices = match rules::rule(key).map(|r| r.kind) {
                Some(ValueKind::Choice(options)) => options,
                _ => &[],
            };
            (value.clone(), Some(prompt(c.title, value, choices)), None)
        }
    }
}

fn prompt(title: &str, initial: String, choices: &[&str]) -> MenuPrompt {
    MenuPrompt {
        label: title.to_string(),
        initial,
        secret: false,
        choices: choices.iter().map(|c| (*c).to_string()).collect(),
    }
}

/// The registry's help line of the control's key, else its doc.
fn help(c: &Control) -> String {
    if c.id == "effort" {
        return EFFORT_HELP.to_string();
    }
    c.keys.first().and_then(|key| Registry::shared().get(key)).map_or_else(String::new, |k| {
        if k.help.is_empty() { k.doc.to_string() } else { k.help.clone() }
    })
}

fn value_of<'a>(leaves: &'a [Leaf], key: &str) -> Option<&'a Value> {
    leaves.iter().find(|l| l.key == key).map(|l| &l.value)
}

fn text_of(key: &str, value: Option<&Value>) -> String {
    value.map_or_else(|| "unset".to_string(), |v| settings_units::human(key, v))
}

/// A model list as a cell: the names in order, `unset` when empty.
fn models_text(value: Option<&Value>) -> String {
    let names: Vec<&str> = value.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    if names.is_empty() { "unset".to_string() } else { names.join(", ") }
}

fn shipped(key: &str) -> Option<&'static str> {
    Registry::shared().get(key)?.default.as_ref()?.as_str()
}

/// `auto` at the shipped defaults, the shared level when the five agree, else `custom`.
fn effort_word(keys: &[&str], leaves: &[Leaf]) -> String {
    let values: Vec<Option<&str>> = keys.iter().map(|k| value_of(leaves, k).and_then(Value::as_str)).collect();
    if keys.iter().zip(&values).all(|(k, v)| *v == shipped(k)) {
        return "auto".to_string();
    }
    match values.first().copied().flatten() {
        Some(level) if LEVELS.contains(&level) && values.iter().all(|v| *v == Some(level)) => level.to_string(),
        _ => "custom".to_string(),
    }
}

fn commit_word(stored: &str) -> &str {
    COMMIT_WORDS.iter().find(|(s, _)| *s == stored).map_or(stored, |(_, shown)| shown)
}

/// Whether both decision sources are configured, so there is one to choose.
fn both_sources(cx: &CommandCx<'_>) -> bool {
    let lanes = cx.get::<SourceState>().map(|s| s.report()).unwrap_or_default();
    [Source::Google, Source::Jev].iter().all(|source| lanes.iter().any(|l| l.source == *source))
}

fn source_in_use(cx: &CommandCx<'_>) -> String {
    cx.get::<SourceState>().and_then(|s| s.in_use()).map_or_else(|| "none in use".to_string(), |c| c.label())
}

/// The preset the loader applies (session, project file, user file, default); it is not a merged leaf.
fn preset(cx: &CommandCx<'_>, home: &TeffHome) -> String {
    let session = layers::session_overrides()
        .iter()
        .rev()
        .find(|(key, _)| key == "workflow.preset")
        .map(|(_, value)| value.trim_matches('"').to_string());
    session
        .or_else(|| file_preset(&cx.project().root.join(".teff")))
        .or_else(|| file_preset(home.root()))
        .or_else(|| shipped("workflow.preset").map(str::to_string))
        .unwrap_or_default()
}

/// The `preset` of the workflow file in `dir`, if it names one.
fn file_preset(dir: &Path) -> Option<String> {
    let (path, format) = layers::workflow_path(dir);
    let text = std::fs::read_to_string(path).ok()?;
    match format {
        Format::Toml => text.parse::<toml_edit::DocumentMut>().ok()?.get("preset")?.as_str().map(str::to_string),
        Format::Json => serde_json::from_str::<Value>(&text).ok()?.get("preset")?.as_str().map(str::to_string),
    }
}

/// Enter on the decisions row: writes what the switch answers, or says its line; true when it asked for consent.
fn decide(cx: &mut CommandCx<'_>, home: &TeffHome, launch: &Path, target: Target) -> bool {
    let current = match config::load_with_sources(home, cx.project(), cx.library(), launch) {
        Ok((settings, sources)) => {
            let leaves = config::leaves(&settings, &sources);
            text_of("judge.mode", value_of(&leaves, "judge.mode"))
        }
        Err(e) => {
            complain(cx, &format!("cannot read the settings: {e}"));
            return false;
        }
    };
    match settings_decisions::toggle(cx, &current) {
        Toggle::Set(value) => put(cx, home, "judge.mode", &value, target),
        Toggle::Unchanged(line) => say(cx, &line),
        Toggle::Ask(asks) => {
            if let Some(first) = asks.first() {
                question(cx, Purpose::Mode, first);
                return true;
            }
        }
    }
    false
}

fn source_named(name: &str) -> Option<Source> {
    [Source::Google, Source::Jev].into_iter().find(|s| s.as_str() == name)
}

/// A new `judge.source`: one without consent is asked first; true when it asked.
fn choose_source(cx: &mut CommandCx<'_>, home: &TeffHome, name: &str, target: Target) -> bool {
    let Some(source) = source_named(name) else {
        put(cx, home, "judge.source", name, target);
        return false;
    };
    match settings_decisions::pick_source(cx, source) {
        Toggle::Set(value) => put(cx, home, "judge.source", &value, target),
        Toggle::Unchanged(line) => say(cx, &line),
        Toggle::Ask(asks) => {
            if let Some(first) = asks.first() {
                question(cx, Purpose::Source(source), first);
                return true;
            }
        }
    }
    false
}

/// Shows one consent question: the whole text, then a row answered yes or no, `no` first.
fn question(cx: &CommandCx<'_>, purpose: Purpose, ask: &SourceAsk) {
    say(cx, &ask.text);
    let scope = match purpose {
        Purpose::Mode => "mode",
        Purpose::Source(_) => "source",
    };
    let id = format!("consent:{scope}:{}", ask.source.as_str());
    let mut row = menu_row(&id, vec![ask.source.vendor().to_string(), "no".to_string(), ask.text.clone()]);
    row.prompt = Some(prompt(ask.text.lines().next_back().unwrap_or_default(), "no".to_string(), &["no", "yes"]));
    open_menu(
        cx,
        "config",
        Menu {
            menu: FIRST_MENU.into(),
            title: "Consent for decisions".into(),
            columns: vec!["source".into(), "answer".into(), "about".into()],
            rows: vec![row],
            keys: vec![menu_key("enter", "answer"), menu_key("esc", "close")],
            selected: Some(id),
            ..Menu::default()
        },
    );
}

/// The yes or no on a consent row `<scope>:<source>`: stores it, writes what follows, and asks about the next source.
fn reply(cx: &mut CommandCx<'_>, home: &TeffHome, launch: &Path, asked: &str, yes: bool, target: Target) {
    let Some((scope, source)) = asked.split_once(':').and_then(|(scope, name)| Some((scope, source_named(name)?))) else {
        return;
    };
    let (purpose, control, key) = if scope == "source" {
        (Purpose::Source(source), "source", "judge.source")
    } else {
        (Purpose::Mode, "decisions", "judge.mode")
    };
    let toggled = match purpose {
        Purpose::Mode => settings_decisions::toggle(cx, "off"),
        Purpose::Source(wanted) => settings_decisions::pick_source(cx, wanted),
    };
    let asks = match toggled {
        Toggle::Ask(asks) => asks,
        Toggle::Set(value) => {
            put(cx, home, key, &value, target);
            return open(cx, home, launch, Some(control));
        }
        Toggle::Unchanged(line) => {
            say(cx, &line);
            return open(cx, home, launch, Some(control));
        }
    };
    let Some(ask) = asks.iter().find(|a| a.source == source) else {
        return open(cx, home, launch, Some(control));
    };
    let agreed: &[Source] = if yes { &[source] } else { &[] };
    // the switch asks Google first, then Jev
    let next = asks.iter().find(|a| purpose == Purpose::Mode && source == Source::Google && a.source == Source::Jev);
    match settings_decisions::answer(cx, purpose, std::slice::from_ref(ask), agreed) {
        Toggle::Set(value) => put(cx, home, key, &value, target),
        // a refusal is not final while a source is still to be asked
        Toggle::Unchanged(line) if next.is_none() || line != settings_decisions::STAYS_OFF => say(cx, &line),
        _ => {}
    }
    match next {
        Some(ask) => question(cx, purpose, ask),
        None => open(cx, home, launch, Some(control)),
    }
}

/// Writes one key from the text a row's editor answered, then reloads the session.
fn put(cx: &mut CommandCx<'_>, home: &TeffHome, key: &str, text: &str, target: Target) {
    let value = match key {
        "workflow.git.commit" => COMMIT_WORDS.iter().find(|(_, shown)| *shown == text).map_or(text, |(s, _)| s).to_string(),
        "workflow.budget.session_usd" => match settings_units::parse(key, text) {
            Ok(v) => v.to_string(),
            Err(e) => return complain(cx, &e),
        },
        _ => text.to_string(),
    };
    match config::set(home, cx.project(), key, &value, target) {
        Ok(_) => {
            say(cx, &confirm::set(&settings_index::title(key), &value, scope(target)));
            applied(cx);
        }
        Err(e) => complain(cx, &e.to_string()),
    }
}

fn scope(target: Target) -> Scope {
    match target {
        Target::Project => Scope::Project,
        Target::Global => Scope::User,
    }
}

/// Writes `level` to every effort key, or removes them all for `auto`.
fn set_effort(cx: &mut CommandCx<'_>, home: &TeffHome, keys: &[&str], level: &str, target: Target) {
    if !LEVELS.contains(&level) {
        return complain(cx, &format!("effort must be one of {}", LEVELS.join("|")));
    }
    let written = if level == "auto" {
        remove_keys(home, &cx.project().root, keys, target)
    } else {
        keys.iter().try_for_each(|key| {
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

/// Removes `workflow.effort.*` keys from the workflow file `target` names; a missing file holds none.
fn remove_keys(home: &TeffHome, root: &Path, keys: &[&str], target: Target) -> Result<(), String> {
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
    let names = keys.iter().filter_map(|k| k.strip_prefix("workflow.effort."));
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
