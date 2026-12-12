//! `/settings` (also `/config`): every merged setting as a menu row under a search box, a
//! category chip and a changed-only switch; Enter changes the row through the editor, a cycle or
//! a picker, and writes through the same path as `teff config <key> <value>`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_row, open_menu, say};
use super::model::{choice_columns, choice_rows};
use super::registry::{Command, CommandSpec};
use super::settings_first::{self, FIRST_MENU, Next};
use super::settings_index::{self, CATEGORIES, CHIPS, Setting};
use super::settings_units;
use crate::config::rules::{self, ValueKind};
use crate::config::schema::{ConfigFile, Key, Registry, Tier};
use crate::config::{self, Leaf, Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuPrompt, MenuSearch};

pub const CONFIG_MENU: &str = "config";
/// The picker `enter` opens on a key with fixed options.
pub const PICK_MENU: &str = "config.pick";

/// The longest option list an inline cycle takes; a longer one opens a picker.
const CYCLE_MAX: usize = 6;

/// What the screen shows: the query, the category chip and the changed-only switch.
#[derive(Default)]
struct Screen {
    query: String,
    chip: usize,
    changed_only: bool,
}

pub struct ConfigCommand {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    /// `ctrl+g` pins the target; `None` follows the layer that sets the key.
    target: Mutex<Option<Target>>,
    /// The key the open picker writes.
    picking: Mutex<Option<String>>,
    screen: Mutex<Screen>,
    /// The leaves loaded when the screen opened; a write, a scope flip or a fresh open reloads them.
    loaded: Mutex<Option<Vec<Leaf>>>,
}

impl ConfigCommand {
    pub fn new(home: TeffHome, launch: PathBuf) -> Self {
        ConfigCommand {
            spec: CommandSpec::new("config", "Browse and edit settings", "/config"),
            home,
            launch,
            target: Mutex::new(None),
            picking: Mutex::new(None),
            screen: Mutex::new(Screen::default()),
            loaded: Mutex::new(None),
        }
    }

    fn pinned(&self) -> Option<Target> {
        *self.target.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn set_picking(&self, key: Option<String>) {
        *self.picking.lock().unwrap_or_else(|p| p.into_inner()) = key;
    }

    fn screen<T>(&self, f: impl FnOnce(&mut Screen) -> T) -> T {
        f(&mut self.screen.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The rows the menu shows: every leaf but the hidden keys, read from disk only when nothing
    /// is loaded (see `reload`).
    fn leaves(&self, cx: &CommandCx<'_>) -> Result<Vec<Leaf>, String> {
        if let Some(list) = self.loaded.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            return Ok(list);
        }
        let (settings, sources) =
            config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch)
                .map_err(|e| e.to_string())?;
        let list = config::visible_leaves(&settings, &sources);
        *self.loaded.lock().unwrap_or_else(|p| p.into_inner()) = Some(list.clone());
        Ok(list)
    }

    /// Forgets the loaded leaves: the next draw reads the layers again.
    fn reload(&self) {
        *self.loaded.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// One leaf by key, hidden or not: a write to a hidden key still finds its layer.
    fn leaf(&self, cx: &CommandCx<'_>, key: &str) -> Option<Leaf> {
        let (settings, sources) =
            config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch).ok()?;
        config::leaves(&settings, &sources).into_iter().find(|l| l.key == key)
    }

    /// Opens the screen on the first row.
    fn open(&self, cx: &CommandCx<'_>) {
        self.open_with(cx, None, None);
    }

    /// `selected` names the row to keep under the cursor, if it is still listed; `note`
    /// replaces the footer once.
    // [SOT:settings:search] the `/settings` screen: query, category chip and changed-only over the index.
    fn open_with(&self, cx: &CommandCx<'_>, selected: Option<String>, note: Option<String>) {
        let leaves = match self.leaves(cx) {
            Ok(l) => l,
            Err(e) => {
                complain(cx, &format!("cannot read the settings: {e}"));
                return;
            }
        };
        let root = cx.project().root.clone();
        let (query, chip, changed_only) = self.screen(|s| (s.query.clone(), s.chip, s.changed_only));

        let mut listed: Vec<(Setting, Leaf, u8)> = leaves
            .into_iter()
            .filter_map(|l| {
                let mut setting = settings_index::for_key(&l.key);
                // the concrete key, so `providers.acme.key_env` is an exact hit
                setting.key = l.key.clone();
                if chip > 0 && setting.category != CHIPS[chip] {
                    return None;
                }
                if changed_only && l.source == "default" {
                    return None;
                }
                let tier = settings_index::rank(&setting, &query, &cell(&l.value))?;
                Some((setting, l, tier))
            })
            .collect();
        // index order (category, then key), then a stable sort by tier
        listed.sort_by_key(|(s, _, _)| (CATEGORIES.iter().position(|c| *c == s.category), s.key.clone()));
        listed.sort_by_key(|(_, _, tier)| *tier);

        let rows: Vec<_> = listed
            .iter()
            .map(|(setting, l, _)| {
                let in_file = file_only(&l.key).is_some();
                let value = if in_file { "file".to_string() } else { settings_units::human(&l.key, &l.value) };
                let mut row = menu_row(
                    &l.key,
                    vec![setting.title.clone(), value, where_cell(&l.source, &root), l.key.clone()],
                );
                row.dim = l.source == "default";
                row.prompt = if in_file { None } else { row_prompt(&l.key, &setting.title, &l.value) };
                row
            })
            .collect();
        let shown = selected
            .filter(|k| rows.iter().any(|r| &r.key == k))
            .or_else(|| rows.first().map(|r| r.key.clone()));
        let current = listed
            .iter()
            .find(|(_, l, _)| Some(&l.key) == shown.as_ref())
            .map(|(s, l, _)| (s, l));

        let place = match self.pinned() {
            None => "edits go to the file that sets the key (the user file for defaults)",
            Some(Target::Project) => "edits go to the project file (.teff/)",
            Some(Target::Global) => "edits go to the user file",
        };
        let footer = match (note, current) {
            (Some(note), _) => note,
            (None, Some((s, l))) => {
                let values = if s.values.is_empty() { String::new() } else { format!(" [{}]", s.values) };
                let raw = cell(&l.value);
                if settings_units::human(&l.key, &l.value) == raw {
                    format!("{}{values} - {place}", s.description)
                } else {
                    format!("{}{values} - stored {raw} - {place}", s.description)
                }
            }
            (None, None) => format!("no setting matches - {place}"),
        };
        open_menu(
            cx,
            "config",
            Menu {
                menu: CONFIG_MENU.into(),
                title: format!(
                    "Settings  [{}]  changed only: {}",
                    CHIPS[chip],
                    if changed_only { "on" } else { "off" }
                ),
                columns: vec!["setting".into(), "value".into(), "where".into(), "key".into()],
                rows,
                keys: vec![
                    menu_key("enter", "change"),
                    menu_key("tab", "changed only"),
                    menu_key("left/right", "category"),
                    menu_key("ctrl+g", "project/user"),
                    menu_key("esc", "clear, then close"),
                ],
                footer: Some(footer),
                selected: shown,
                search: Some(MenuSearch { query, hint: "type to search".into() }),
                ..Menu::default()
            },
        );
    }

    /// `/settings`, `/settings models`, `/settings <key or words>`.
    fn start(&self, args: &str) {
        let args = args.trim();
        self.reload();
        self.screen(|s| {
            *s = Screen::default();
            match CHIPS.iter().position(|c| c.eq_ignore_ascii_case(args)) {
                Some(chip) if !args.is_empty() => s.chip = chip,
                _ => s.query = args.to_string(),
            }
        });
    }

    /// Where an edit of `leaf` goes now.
    fn target_for(&self, leaf: Option<&Leaf>, root: &Path) -> Target {
        if let Some(t) = self.pinned() {
            return t;
        }
        match leaf {
            Some(l) if Path::new(&l.source).starts_with(root.join(".teff")) => Target::Project,
            _ => Target::Global,
        }
    }

    /// Checks `value` against the key's rule, writes it, reloads the session's models.
    fn write(&self, cx: &mut CommandCx<'_>, key: &str, value: &str, leaf: Option<&Leaf>) {
        let value = match settings_units::parse(key, value) {
            Ok(Value::Number(n)) => n.to_string(),
            _ => value.to_string(),
        };
        let value = value.as_str();
        let typed =
            serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.into()));
        // `set` reads the text as a value first, then as a string; either reading may pass
        let checked = rules::check(key, &typed)
            .or_else(|first| rules::check(key, &Value::String(value.into())).map_err(|_| first));
        if let Err(e) = checked {
            return complain(cx, &e);
        }
        let root = cx.project().root.clone();
        let target = self.target_for(leaf, &root);
        self.reload();
        match config::set(&self.home, cx.project(), key, value, target) {
            Ok(_) => {
                // a credential header is echoed masked, as the menu shows it
                let shown = cell(&rules::display_value(key, Value::String(value.into())));
                let scope = if target == Target::Project { Scope::Project } else { Scope::User };
                say(cx, &confirm::set(&settings_index::title(key), &shown, scope));
                if target == Target::Project && config::is_trusted_surface(key) {
                    say(
                        cx,
                        "this key is part of the project's approved surface; approval will be asked at next start",
                    );
                }
                applied(cx);
            }
            Err(e) => complain(cx, &e.to_string()),
        }
    }

    /// `enter` without a typed value: a picker of the key's options or of the models.
    fn open_picker(&self, cx: &CommandCx<'_>, leaf: &Leaf) {
        let kind = rules::rule(&leaf.key).map(|r| r.kind);
        let current = match &leaf.value {
            Value::Array(items) => items.first().map(cell),
            v => Some(cell(v)),
        };
        let words = |options: &[&str]| -> Vec<_> {
            options.iter().map(|o| menu_row(o, vec![(*o).to_string()])).collect()
        };
        let (columns, rows, pick_keys) = match kind {
            Some(ValueKind::Choice(options)) => {
                let rows = options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| {
                        let label = pick_label(i).map(|c| c.to_string()).unwrap_or_default();
                        menu_row(o, vec![label, (*o).to_string()])
                    })
                    .collect();
                let keys = options
                    .iter()
                    .enumerate()
                    .filter_map(|(i, o)| pick_label(i).map(|c| menu_key(&c.to_string(), o)))
                    .collect();
                (vec!["key".to_string(), "value".to_string()], rows, keys)
            }
            Some(ValueKind::Bool) => (vec!["value".to_string()], words(&["true", "false"]), Vec::new()),
            Some(ValueKind::Model | ValueKind::ModelList) => {
                let choices = cx.models().picker_choices();
                for notice in cx.models().take_picker_notices() {
                    say(cx, &notice);
                }
                if choices.is_empty() {
                    let note = "no models to pick from; add a provider with /provider add <id>";
                    return self.open_with(cx, Some(leaf.key.clone()), Some(note.into()));
                }
                (choice_columns(), choice_rows(&choices, None), Vec::new())
            }
            _ => {
                let note = format!("{} takes a typed value", settings_index::title(&leaf.key));
                return self.open_with(cx, Some(leaf.key.clone()), Some(note));
            }
        };
        let mut keys = vec![menu_key("enter", "choose"), menu_key("esc", "back")];
        keys.extend(pick_keys);
        self.set_picking(Some(leaf.key.clone()));
        open_menu(
            cx,
            "config",
            Menu {
                menu: PICK_MENU.into(),
                title: leaf.key.clone(),
                columns,
                rows,
                keys,
                footer: Some(format!("now {}", current.as_deref().unwrap_or("unset"))),
                selected: current,
                ..Menu::default()
            },
        );
    }

    /// A key of the first view: a model row opens its picker, the rest is `settings_first`'s.
    fn on_first(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        if act.key == "enter" && act.input.is_none() {
            let model = settings_first::controls()
                .into_iter()
                .filter(|c| matches!(c.id, "lead" | "worker") && Some(c.id) == act.row.as_deref())
                .find_map(|c| c.keys.first().copied());
            if let Some(leaf) = model.and_then(|key| self.leaf(cx, key)) {
                return self.open_picker(cx, &leaf);
            }
        }
        let next = settings_first::act(act, cx, &self.home, &self.launch, self.pinned());
        self.reload();
        if next == Next::Advanced {
            self.screen(|s| *s = Screen::default());
            self.open(cx);
        }
    }

    /// A key in the picker: `enter` writes the option, a row label chooses it, `esc` goes back.
    fn on_pick(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(key) = self.picking.lock().unwrap_or_else(|p| p.into_inner()).clone() else {
            return;
        };
        match act.key.as_str() {
            "enter" => {
                let Some(value) = act.row.clone() else { return };
                self.choose(cx, key, &value);
            }
            "esc" => {
                self.set_picking(None);
                self.open_with(cx, Some(key), None);
            }
            label => {
                let Some(c) = single_char(label) else { return };
                let Some(ValueKind::Choice(options)) = rules::rule(&key).map(|r| r.kind) else {
                    return;
                };
                let Some(option) = pick_option(options, c) else { return };
                self.choose(cx, key, option);
            }
        }
    }

    /// Writes `value` for `key`, then draws the screen on that row again.
    fn choose(&self, cx: &mut CommandCx<'_>, key: String, value: &str) {
        let leaf = self.leaf(cx, &key);
        self.write(cx, &key, value, leaf.as_ref());
        self.set_picking(None);
        close_menu(cx, PICK_MENU);
        self.open_with(cx, Some(key), None);
    }
}

impl Command for ConfigCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.start(args);
            if args.trim().is_empty() {
                settings_first::open(cx, &self.home, &self.launch, None);
            } else {
                self.open(cx);
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu == PICK_MENU {
                return self.on_pick(act, cx);
            }
            if act.menu == FIRST_MENU {
                return self.on_first(act, cx);
            }
            match act.key.as_str() {
                // a change of the list resets the selection to its first row
                "search" => {
                    let query = act.input.clone().unwrap_or_default();
                    self.screen(|s| s.query = query);
                    return self.open(cx);
                }
                "tab" => {
                    self.screen(|s| s.changed_only = !s.changed_only);
                    return self.open(cx);
                }
                "left" | "right" => {
                    let step = if act.key == "left" { CHIPS.len() - 1 } else { 1 };
                    self.screen(|s| s.chip = (s.chip + step) % CHIPS.len());
                    return self.open(cx);
                }
                _ => {}
            }
            let root = cx.project().root.clone();
            let leaf = act.row.as_deref().and_then(|key| self.leaf(cx, key));
            match (act.key.as_str(), act.row.clone()) {
                ("ctrl+g", row) => {
                    let flipped = match self.target_for(leaf.as_ref(), &root) {
                        Target::Project => Target::Global,
                        Target::Global => Target::Project,
                    };
                    *self.target.lock().unwrap_or_else(|p| p.into_inner()) = Some(flipped);
                    self.reload();
                    self.open_with(cx, row, None);
                }
                ("enter", Some(key)) => match (act.input.as_deref(), leaf.as_ref()) {
                    // the editor or the cycle answered: write the value
                    (Some(value), l) => {
                        self.write(cx, &key, value.trim(), l);
                        self.open_with(cx, Some(key), None);
                    }
                    (None, Some(l)) => match file_only(&key) {
                        Some(row) => {
                            let file = match row.file {
                                ConfigFile::Config => "config.toml",
                                ConfigFile::Workflow => "workflow.toml",
                            };
                            say(cx, &format!("{key} is set in {file} as {}", row.file_path()));
                            say(cx, &format!("teff config {key} <value>"));
                            self.open_with(cx, Some(key), None);
                        }
                        None => self.open_picker(cx, l),
                    },
                    (None, None) => self.open_with(cx, Some(key), None),
                },
                _ => {}
            }
        })
    }
}

/// The registry row of a key only a file sets; `None` for a key the screen edits.
fn file_only(key: &str) -> Option<&'static Key> {
    Registry::shared().get(key).filter(|k| k.tier == Some(Tier::File))
}

/// The editor a row's Enter opens: a cycle for a boolean or up to `CYCLE_MAX` options, the
/// value as text for the typed kinds, none for the kinds that open a picker.
fn row_prompt(key: &str, title: &str, value: &Value) -> Option<MenuPrompt> {
    let kind = rules::rule(key).map(|r| r.kind);
    let choices: Vec<String> = match kind {
        Some(ValueKind::Bool) => vec!["true".into(), "false".into()],
        Some(ValueKind::Choice(options)) if options.len() <= CYCLE_MAX => {
            options.iter().map(|o| (*o).to_string()).collect()
        }
        Some(ValueKind::Choice(_) | ValueKind::Model | ValueKind::ModelList) => return None,
        _ => Vec::new(),
    };
    Some(MenuPrompt {
        label: format!("{title} {}", bound(key)).trim_end().to_string(),
        initial: settings_units::human(key, value),
        secret: false,
        choices,
    })
}

/// The bound of a key as a cell: `(0-1)`, `(manual|auto)`; empty for free text.
fn bound(key: &str) -> String {
    rules::rule(key)
        .and_then(|r| r.kind.label())
        .map_or_else(String::new, |l| format!("({l})"))
}

/// The one-keypress label of picker row `i`: `1` to `9`, then `a` to `z`; none past 35.
fn pick_label(i: usize) -> Option<char> {
    match i {
        0..=8 => Some((b'1' + i as u8) as char),
        9..=34 => Some((b'a' + (i - 9) as u8) as char),
        _ => None,
    }
}

/// The option a label chooses in the picker's options.
fn pick_option(options: &[&'static str], label: char) -> Option<&'static str> {
    options.iter().enumerate().find_map(|(i, o)| (pick_label(i) == Some(label)).then_some(*o))
}

/// The character of a one-character key, if it is one.
fn single_char(key: &str) -> Option<char> {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

/// A value as shown in a cell and offered for editing: strings bare, everything else JSON.
fn cell(v: &Value) -> String {
    match v {
        Value::Null => "unset".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Which layer set a key: `default`, `project` (under `.teff/`), else `user`.
fn where_cell(source: &str, root: &Path) -> String {
    if source == "default" {
        "default".into()
    } else if Path::new(source).starts_with(root.join(".teff")) {
        "project".into()
    } else if Path::new(source).is_absolute() {
        "user".into()
    } else {
        source.to_string()
    }
}

/// A source path relative to the project when it lies inside it.
pub(crate) fn short_source(source: &str, root: &Path) -> String {
    match Path::new(source).strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => source.to_string(),
    }
}
