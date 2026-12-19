//! `/settings` (also `/config`): the six groups, the Changed tab, the search over every other setting, and the write.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, is_live, menu_key, menu_row, open_menu, say};
use super::model::{choice_columns, choice_rows};
use super::registry::{Command, CommandSpec, Registry as Commands};
use super::settings_first::{self, EFFORT_HELP, FIRST_MENU};
use super::settings_groups::{EFFORT, GROUPS, GroupRow};
use super::settings_index::{self, CATEGORIES, Setting};
use super::settings_units;
use crate::config::layers::{self, Format};
use crate::config::rules::{self, ValueKind};
use crate::config::schema::{Key, Registry, Tier};
use crate::config::{self, Leaf, Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuEmpty, MenuPrompt, MenuRow, MenuSearch};

/// The lifetime of the prompt cache.
const CACHE_TTL: &str = "cache.ttl";
/// The command that owns the keys of the settings menus.
const OWNER: &str = "config";
/// The key of the preset, which the loader reads from the files itself.
const PRESET: &str = "workflow.preset";
/// The picker `enter` opens on a key with fixed options.
pub const PICK_MENU: &str = "config.pick";

/// The longest option list an inline cycle takes; a longer one opens a picker.
const CYCLE_MAX: usize = 6;

/// Settings nothing reads: no menu lists them.
const UNUSED: [&str; 1] = ["general.update_check"];

/// The words that open the menu of their own instead of a search: the word and the command.
const MENUS: [(&str, &str); 4] = [("harness", "harness"), ("cache", "cache"), ("hooks", "hooks"), ("output", "output-style")];

/// What the screen shows: the query typed into it and the tab it is on.
#[derive(Default)]
struct Screen {
    query: String,
    tab: usize,
    /// The engine holds a search box for this screen, even when its query is empty.
    engine: bool,
    /// The bare `/settings` lists every setting for the screen to rank.
    all: bool,
}

pub struct ConfigCommand {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    /// `ctrl+g` pins the target until the screen closes; `None` follows the layer that sets the key.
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

    /// The merged leaves but the hidden keys, plus each visible key with no leaf; read from disk only when nothing is loaded.
    fn leaves(&self, cx: &CommandCx<'_>) -> Result<Vec<Leaf>, String> {
        if let Some(list) = self.loaded.lock().unwrap_or_else(|p| p.into_inner()).clone() {
            return Ok(list);
        }
        let (settings, sources) =
            config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch)
                .map_err(|e| e.to_string())?;
        let mut list = config::visible_leaves(&settings, &sources);
        list.retain(|l| !UNUSED.contains(&l.key.as_str()));
        let mut have: HashSet<String> = list.iter().map(|l| l.key.clone()).collect();
        for key in Registry::shared().all() {
            if !key.hidden && !key.path.contains('*') && !UNUSED.contains(&key.path) && have.insert(key.path.to_string()) {
                list.push(unset(key));
            }
        }
        if let Some(found) = self.preset(cx) {
            match list.iter_mut().find(|l| l.key == PRESET) {
                Some(l) => *l = found,
                None => list.push(found),
            }
        }
        *self.loaded.lock().unwrap_or_else(|p| p.into_inner()) = Some(list.clone());
        Ok(list)
    }

    /// The preset the loader applies (session, project file, user file); it is not a merged leaf.
    fn preset(&self, cx: &CommandCx<'_>) -> Option<Leaf> {
        let session = layers::session_overrides()
            .iter()
            .rev()
            .find(|(k, _)| k == PRESET)
            .map(|(_, value)| (value.trim_matches('"').to_string(), "session".to_string()));
        let (value, source) = session
            .or_else(|| file_preset(&cx.project().root.join(".teff")))
            .or_else(|| file_preset(self.home.root()))?;
        Some(Leaf { key: PRESET.to_string(), value: Value::String(value), source })
    }

    /// Forgets the loaded leaves: the next draw reads the layers again.
    fn reload(&self) {
        *self.loaded.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// One leaf by key, hidden or not: a write to a hidden key still finds its layer.
    fn leaf(&self, cx: &CommandCx<'_>, key: &str) -> Option<Leaf> {
        let merged = config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch)
            .ok()
            .and_then(|(settings, sources)| config::leaves(&settings, &sources).into_iter().find(|l| l.key == key));
        let preset = if key == PRESET { self.preset(cx) } else { None };
        preset.or(merged).or_else(|| Registry::shared().all().iter().find(|k| k.path == key).map(unset))
    }

    /// Draws the screen on the first row.
    fn open(&self, cx: &CommandCx<'_>) {
        self.open_with(cx, None, None);
    }

    /// `selected` is the row to keep under the cursor if still listed; `note` replaces the footer once.
    // [SOT:settings:search] the `/settings` screen: a group, the changed rows, or the search over every setting.
    fn open_with(&self, cx: &CommandCx<'_>, selected: Option<String>, note: Option<String>) {
        let leaves = match self.leaves(cx) {
            Ok(l) => l,
            Err(e) => {
                complain(cx, &format!("cannot read the settings: {e}"));
                return;
            }
        };
        let root = cx.project().root.clone();
        let (query, tab, engine, all) = self.screen(|s| (s.query.clone(), s.tab, s.engine, s.all));
        let searching = !query.trim().is_empty();
        let mut rows = if searching {
            search_rows(&leaves, &query)
        } else if all {
            search_rows(&leaves, "")
        } else if let Some(group) = GROUPS.get(tab) {
            settings_first::group_rows(group, &leaves)
        } else {
            settings_first::changed_rows(&leaves)
        };
        if let Some(row) = rows.iter_mut().find(|r| r.key == CACHE_TTL)
            && let Some(note) = self.cache_note(cx)
        {
            row.help = Some(match row.help.take() {
                Some(help) => format!("{note} - {help}"),
                None => note,
            });
        }
        let shown = selected
            .filter(|k| rows.iter().any(|r| &r.key == k))
            .or_else(|| rows.first().map(|r| r.key.clone()));
        let current = shown.as_ref().and_then(|k| leaves.iter().find(|l| &l.key == k));
        let place = match self.target_for(current, &root) {
            Target::Project => "saved for this project",
            Target::Global => "saved for you",
        };
        let footer = match (note, shown.as_deref(), current) {
            (Some(note), _, _) => Some(note),
            (None, Some(EFFORT), _) => Some(EFFORT_HELP.to_string()),
            (None, _, Some(leaf)) => Some(footer_of(leaf)),
            (None, Some(_), None) => None,
            (None, None, _) => searching.then(|| "no setting matches".to_string()),
        };
        let empty = (rows.is_empty() && !searching && tab >= GROUPS.len()).then(|| MenuEmpty {
            status: "Nothing differs from the defaults".to_string(),
            key: None,
            action: None,
            cli: None,
        });
        open_menu(
            cx,
            OWNER,
            Menu {
                menu: FIRST_MENU.into(),
                title: "Settings".into(),
                columns: vec!["setting".into(), "value".into()],
                rows,
                keys: vec![menu_key("enter", "change"), menu_key("ctrl+g", place), menu_key("esc", "close")],
                footer,
                selected: shown,
                search: if engine { Some(MenuSearch { query, hint: "Search all settings".into() }) } else { None },
                empty,
                tabs: settings_first::tabs(),
                tab,
            },
        );
    }

    /// What the provider in use does with the cache lifetime: what it takes and what is used, or that it sets its own.
    // [SOT:cache:lifetime] The note of the lifetime row says what the provider accepts and what is used.
    fn cache_note(&self, cx: &CommandCx<'_>) -> Option<String> {
        let key = cx.models().current(crate::protocol::Role::Orchestrator)?;
        let settings = config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch).ok()?.0;
        let registry =
            teff_provider::provider::Registry::load(&self.home.cache(), &crate::providers::provider_settings(&settings.config)).ok()?;
        let provider = registry.provider(&key.provider)?;
        let entry = provider.model_or_default(&key.model);
        let name = provider.name.as_str();
        if teff_provider::cache::mode(&entry, provider) != teff_provider::cache::CacheMode::Explicit {
            return Some(format!("{name} sets its own cache lifetime"));
        }
        let accepted = teff_provider::cache::accepted(&entry, provider);
        if accepted.is_empty() {
            return None;
        }
        let asked = crate::config::cache::policy(&settings, crate::config::Role::Orchestrator).ttl;
        let used = teff_provider::cache::fit(asked, accepted);
        let words = |ttl| settings_first::value_text(CACHE_TTL, &Value::String(crate::config::cache::ttl_str(ttl)));
        let takes: Vec<String> = accepted.iter().map(|t| words(*t)).collect();
        Some(format!("{name} takes {}: {} in use", takes.join(" or "), words(used)))
    }

    /// A lone word that names the tab holding every hit opens that tab; the screen keeps the search otherwise.
    fn settle(&self, cx: &CommandCx<'_>) {
        let query = self.screen(|s| s.query.clone());
        if query.trim().is_empty() {
            return;
        }
        let Ok(leaves) = self.leaves(cx) else { return };
        if let Some(tab) = lone_tab(&leaves, &query) {
            self.screen(|s| {
                s.query.clear();
                s.tab = tab;
            });
        }
    }

    /// `/settings`, `/settings models`, `/settings changed`, `/settings <key or words>`.
    fn start(&self, args: &str) {
        let args = args.trim();
        self.reload();
        *self.target.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.screen(|s| {
            *s = Screen::default();
            match settings_first::tab_of(args) {
                Some(tab) if !args.is_empty() => s.tab = tab,
                _ => {
                    s.query = args.to_string();
                    s.engine = !args.is_empty();
                    s.all = args.is_empty();
                }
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
        let value = settings_first::stored(key, value);
        let value = match settings_units::parse(key, &value) {
            Ok(Value::Number(n)) => n.to_string(),
            _ => value,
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
                let shown = settings_first::value_text(key, &rules::display_value(key, typed));
                let scope = if target == Target::Project { Scope::Project } else { Scope::User };
                let label = settings_first::plain_name(key);
                let model = matches!(rules::rule(key).map(|r| r.kind), Some(ValueKind::Model | ValueKind::ModelList));
                let sentence = if model {
                    confirm::set(&label, &shown, scope)
                } else {
                    confirm::saved(&label, &shown, scope, !is_live(key))
                };
                say(cx, &sentence);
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
            OWNER,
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

    /// `enter` on a row: a typed or chosen value is written; none opens the row's picker or names the file.
    fn on_enter(&self, act: &MenuAct, cx: &mut CommandCx<'_>, key: String, leaf: Option<Leaf>) {
        match act.input.as_deref().map(str::trim) {
            Some(level) if key == EFFORT => {
                let target = self.pinned().unwrap_or(Target::Global);
                self.reload();
                settings_first::set_effort(cx, &self.home, level, target);
                self.reload();
                self.open_with(cx, Some(key), None);
            }
            Some(value) => {
                self.write(cx, &key, value, leaf.as_ref());
                self.open_with(cx, Some(key), None);
            }
            None => match (file_only(&key), leaf.as_ref()) {
                (Some(row), _) => {
                    say(cx, &format!("{key} is set in {} as {}", row.file.name(), row.file_path()));
                    say(cx, &format!("teff config {key} <value>"));
                    self.open_with(cx, Some(key), None);
                }
                (None, Some(l)) => self.open_picker(cx, l),
                (None, None) => self.open_with(cx, Some(key), None),
            },
        }
    }
}

impl Command for ConfigCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.start(args);
            if let Some((_, name)) = MENUS.iter().find(|(word, _)| word.eq_ignore_ascii_case(args.trim()))
                && let Some(found) = cx.get::<Commands>().and_then(|r| r.find(name))
            {
                return found.run("", cx).await;
            }
            self.settle(cx);
            self.open(cx);
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu == PICK_MENU {
                return self.on_pick(act, cx);
            }
            // typing changes the list: the selection starts again on its first row
            if act.key == "search" {
                let query = act.input.clone().unwrap_or_default();
                self.screen(|s| {
                    s.query = query;
                    s.engine = true;
                });
                return self.open(cx);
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
                ("enter", Some(key)) => self.on_enter(act, cx, key, leaf),
                _ => {}
            }
        })
    }
}

/// The `preset` of the workflow file in `dir` and the file's path, if it names one.
fn file_preset(dir: &Path) -> Option<(String, String)> {
    let (path, format) = layers::workflow_path(dir);
    let text = std::fs::read_to_string(&path).ok()?;
    let value = match format {
        Format::Toml => text.parse::<toml_edit::DocumentMut>().ok()?.get("preset")?.as_str()?.to_string(),
        Format::Json => serde_json::from_str::<Value>(&text).ok()?.get("preset")?.as_str()?.to_string(),
    };
    Some((value, path.display().to_string()))
}

/// A leaf for a key no layer holds: its default, or `null`.
fn unset(key: &Key) -> Leaf {
    let value = key.default.as_ref().and_then(|d| serde_json::to_value(d).ok()).unwrap_or(Value::Null);
    Leaf { key: key.path.to_string(), value, source: "default".to_string() }
}

/// The footer of a row: what the setting is, its values, and the stored text when the row shows words.
fn footer_of(leaf: &Leaf) -> String {
    let setting = settings_index::for_key(&leaf.key);
    let values = if setting.values.is_empty() { String::new() } else { format!(" [{}]", setting.values) };
    let raw = cell(&leaf.value);
    if settings_units::human(&leaf.key, &leaf.value) == raw {
        format!("{}{values}", setting.description)
    } else {
        format!("{}{values} - stored {raw}", setting.description)
    }
}

/// The index entry a group row is ranked as: its plain name over the key's own words.
fn group_setting(name: &str, key: &str) -> Setting {
    if key == EFFORT {
        return Setting {
            key: key.to_string(),
            title: name.to_string(),
            category: "models",
            description: EFFORT_HELP.to_string(),
            keywords: settings_index::words("effort thinking reasoning depth"),
            default_text: "auto".to_string(),
            values: "auto|low|medium|high".to_string(),
        };
    }
    let mut setting = settings_index::for_key(key);
    setting.title = name.to_string();
    setting
}

/// How well a group entry answers a query: its plain name over the key's own words.
fn entry_tier(entry: &GroupRow, leaves: &[Leaf], query: &str) -> Option<u8> {
    let text = if entry.key == EFFORT {
        settings_first::effort_word(leaves)
    } else {
        leaves.iter().find(|l| l.key == entry.key).map_or_else(String::new, |l| cell(&l.value))
    };
    let plain = settings_index::rank(&group_setting(entry.name, entry.key), query, &text);
    let titled = settings_index::rank(&group_setting(&settings_index::title(entry.key), entry.key), query, &text);
    plain.into_iter().chain(titled).min()
}

/// The one tab that holds every hit of `query`; none when a hit lies outside the tabs or two tabs hold one.
fn lone_tab(leaves: &[Leaf], query: &str) -> Option<usize> {
    let grouped = |key: &str| GROUPS.iter().flat_map(|g| g.rows.iter()).any(|r| r.key == key);
    let outside = leaves.iter().filter(|l| !grouped(&l.key)).any(|l| {
        let mut setting = settings_index::for_key(&l.key);
        setting.key = l.key.clone();
        settings_index::rank(&setting, query, &cell(&l.value)).is_some()
    });
    if outside {
        return None;
    }
    let mut tabs = GROUPS.iter().enumerate().filter(|(_, g)| g.rows.iter().any(|r| entry_tier(r, leaves, query).is_some()));
    match (tabs.next(), tabs.next()) {
        (Some((at, _)), None) => Some(at),
        _ => None,
    }
}

/// The rows a query finds: group rows first, then every other setting with its group as hint, each in `rank` order.
fn search_rows(leaves: &[Leaf], query: &str) -> Vec<MenuRow> {
    let mut grouped: Vec<&str> = Vec::new();
    let mut first: Vec<(u8, MenuRow)> = Vec::new();
    for entry in GROUPS.iter().flat_map(|g| g.rows.iter()) {
        if grouped.contains(&entry.key) {
            continue;
        }
        grouped.push(entry.key);
        let Some(row) = settings_first::row_of(entry.name, entry.key, leaves, false) else { continue };
        if let Some(tier) = entry_tier(entry, leaves, query) {
            first.push((tier, row));
        }
    }
    first.sort_by_key(|(tier, _)| *tier);
    let mut rest: Vec<(u8, Option<usize>, String, MenuRow)> = Vec::new();
    for leaf in leaves.iter().filter(|l| !grouped.contains(&l.key.as_str())) {
        let mut setting = settings_index::for_key(&leaf.key);
        // the concrete key, so `providers.acme.key_env` is an exact hit
        setting.key = leaf.key.clone();
        let Some(tier) = settings_index::rank(&setting, query, &cell(&leaf.value)) else { continue };
        let category = CATEGORIES.iter().position(|c| *c == setting.category);
        rest.push((tier, category, leaf.key.clone(), settings_first::setting_row(&setting.title, leaf, true)));
    }
    rest.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    first.into_iter().map(|(_, row)| row).chain(rest.into_iter().map(|(.., row)| row)).collect()
}

/// The registry row of a key only the files set (version, stages, hooks, effort, file-tier text); `None` if the screen edits it.
pub(super) fn file_only(key: &str) -> Option<&'static Key> {
    let row = Registry::shared().get(key)?;
    let named = key == "workflow.version"
        || key.starts_with("workflow.stage.")
        || key.starts_with("hooks.")
        || key.starts_with("workflow.effort.");
    let text = row.tier == Some(Tier::File)
        && matches!(row.kind.0, ValueKind::Text | ValueKind::Model | ValueKind::ModelList);
    (named || text).then_some(row)
}

/// The editor of a row: a cycle for a boolean or up to `CYCLE_MAX` options, text for typed kinds, none for pickers.
pub(super) fn row_prompt(key: &str, title: &str, value: &Value) -> Option<MenuPrompt> {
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

/// A source path relative to the project when it lies inside it.
pub(crate) fn short_source(source: &str, root: &Path) -> String {
    match Path::new(source).strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => source.to_string(),
    }
}
