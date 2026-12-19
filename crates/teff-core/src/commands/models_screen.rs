//! The `/model` screen: the model list of one role under six role tabs; Enter saves, `s` picks for the session.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;
use teff_provider::fallback::ModelKey;

use super::agent_config::{files_setting, role_rows, scope_menu};
use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_row, open_menu, say};
use super::model::{DEFAULT_ROLE, next_effort, parse_key, parse_role, write_role};
use super::MODEL_COLUMNS;
use crate::config::{self, Settings, Target, TeffHome};
use crate::engine::CommandCx;
use crate::judge_source::SourceState;
use crate::models::ModelChoice;
use crate::protocol::{Menu, MenuAct, MenuRow, MenuTab, Role, RowMark};

const SCREEN: &str = "models";
const SCOPE: &str = "models.scope";

/// The row of the pseudo-role `workflow.roles.default`.
pub(crate) const MAIN: &str = "main";
/// The row of the decision (judge) model.
pub(crate) const DECISION: &str = "decision";

/// The list row that clears a role so it follows Main.
const SAME_AS_MAIN: &str = "-";

const ROWS: [(&str, &str); 7] = [
    (MAIN, "Main"),
    ("orchestrator", "Orchestrator"),
    ("implementor", "Implementor"),
    ("worker", "Worker"),
    ("reviewer", "Reviewer"),
    ("utility", "Utility"),
    (DECISION, "Decision"),
];

/// The six tabs of the list in screen order: the role each opens and its name.
const TABS: [(&str, &str); 6] = [
    (MAIN, "Lead"),
    ("worker", "Worker"),
    ("orchestrator", "Planner"),
    ("implementor", "Writer"),
    ("reviewer", "Reviewer"),
    ("utility", "Helper"),
];

/// `main` is `workflow.roles.default`; every other row names its own role.
fn file_role(row: &str) -> &str {
    if row == MAIN { DEFAULT_ROLE } else { row }
}

/// The row a typed role names: `default` is a synonym of `main`.
pub(crate) fn row_for(text: &str) -> Option<&'static str> {
    if text == DEFAULT_ROLE {
        return Some(MAIN);
    }
    ROWS.iter().map(|(key, _)| *key).find(|key| *key == text)
}

pub(crate) fn label(row: &str) -> &'static str {
    ROWS.iter().find(|(key, _)| *key == row).map_or("Model", |(_, label)| label)
}

/// What the screen remembers between two key presses.
#[derive(Default)]
struct State {
    /// Session picks by row: the role's model for this session.
    sessions: HashMap<String, String>,
    /// The rows whose session pick is Main's, not their own: a later Main pick replaces them.
    from_main: HashSet<String>,
    flow: Option<Flow>,
    /// The words typed into the search of the list.
    query: String,
}

/// The list in view: its role, and the model Enter chose while the scope is asked.
#[derive(Clone)]
struct Flow {
    row: String,
    chosen: Option<Option<ModelKey>>,
}

struct RowData {
    key: &'static str,
    /// The row's own model: a session pick or the first model a file sets.
    own: Option<String>,
    /// `own`, else Main's.
    effective: Option<String>,
}

// [SOT:models:screen] The `/model` screen: inheritance, scope, session-only picks and effort.
pub(super) struct Screen {
    home: TeffHome,
    launch: PathBuf,
    state: Mutex<State>,
}

impl Screen {
    pub(super) fn new(home: TeffHome, launch: PathBuf) -> Self {
        Screen { home, launch, state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn flow(&self) -> Option<Flow> {
        self.lock().flow.clone()
    }

    fn set_flow(&self, flow: Option<Flow>) {
        self.lock().flow = flow;
    }

    fn data(&self, cx: &CommandCx<'_>) -> Result<Vec<RowData>, String> {
        let roles = role_rows(&self.home, cx, &self.launch).map_err(|e| format!("cannot read the workflow files: {e}"))?;
        let sessions = self.lock().sessions.clone();
        let own = |key: &str| -> Option<String> {
            if let Some(model) = sessions.get(key) {
                return Some(model.clone());
            }
            roles.iter().find(|r| r.role == file_role(key))?.models.first().cloned()
        };
        let main = own(MAIN);
        Ok(ROWS[..6]
            .iter()
            .map(|(key, _)| {
                let found = own(key);
                let effective = found.clone().or_else(|| main.clone());
                RowData { key, own: found, effective }
            })
            .collect())
    }

    /// The reviewer's model as the cascade would use it.
    fn reviewer_model(rows: &[RowData]) -> Option<String> {
        rows.iter().find(|r| r.key == "reviewer").and_then(|r| r.effective.clone())
    }

    fn settings(&self, cx: &CommandCx<'_>) -> Result<Settings, String> {
        config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch)
            .map(|(settings, _)| settings)
            .map_err(|e| format!("cannot read the settings: {e}"))
    }

    /// The model the role uses now: its own pick or file, else what the session runs it on when that is not the lead's.
    fn in_use(&self, cx: &CommandCx<'_>, row: &str, data: &[RowData]) -> Option<String> {
        let mine = data.iter().find(|r| r.key == row)?;
        if mine.own.is_some() {
            return mine.own.clone();
        }
        let now = cx.models().current(parse_role(row).unwrap_or(Role::Orchestrator)).map(|k| k.to_string());
        if row == MAIN {
            return now;
        }
        let lead = data.iter().find(|r| r.key == MAIN).and_then(|r| r.own.clone());
        now.filter(|model| Some(model) != lead.as_ref())
    }

    /// Opens the list of a role: the lead's when no role is named.
    pub(super) fn open(&self, cx: &CommandCx<'_>, selected: Option<&str>) {
        self.lock().query.clear();
        match selected {
            Some(DECISION) => say(cx, "The decision settings are in /settings; search for decisions"),
            Some(row) => self.open_list(cx, row, None),
            None => self.open_list(cx, MAIN, None),
        }
    }

    /// Draws the model list of `row` on its tab, opening on `on` or the model in use.
    fn open_list(&self, cx: &CommandCx<'_>, row: &str, on: Option<&str>) {
        let choices = cx.models().picker_choices();
        for notice in cx.models().take_picker_notices() {
            say(cx, &notice);
        }
        if choices.is_empty() && row == MAIN {
            return complain(cx, "no models to pick from; add a provider with /provider add <id>");
        }
        let data = match self.data(cx) {
            Ok(d) => d,
            Err(e) => return complain(cx, &e),
        };
        let used = self.in_use(cx, row, &data);
        let query = self.lock().query.clone();
        let words = query.trim().to_lowercase();
        let mut listed: Vec<(String, MenuRow)> = choices
            .iter()
            .filter(|choice| words.is_empty() || choice.key.to_string().to_lowercase().contains(&words))
            .map(|choice| {
                let mut model = model_row(choice);
                if used.as_deref() == Some(model.key.as_str()) {
                    model.mark = RowMark::On;
                    let effort = parse_role(row).and_then(|role| cx.models().effort(role));
                    if let Some(effort) = effort {
                        let said = if effort.as_str() == "none" { "effort none".to_string() } else { format!("{} effort", effort.as_str()) };
                        model.hint = Some(match model.hint.take() {
                            Some(notes) => format!("{said}, {notes}"),
                            None => said,
                        });
                    }
                }
                (choice.key.provider.clone(), model)
            })
            .collect();
        // one block per provider, in the order the providers first appear
        let mut order: Vec<String> = Vec::new();
        for (provider, _) in &listed {
            if !order.contains(provider) {
                order.push(provider.clone());
            }
        }
        listed.sort_by_key(|(provider, _)| order.iter().position(|p| p == provider));
        let mut rows = Vec::new();
        if row != MAIN {
            rows.push(menu_row(SAME_AS_MAIN, vec!["Use same as Main".to_string(), String::new(), String::new()]));
        }
        rows.extend(listed.into_iter().map(|(_, model)| model));
        let selected = on
            .map(str::to_string)
            .or(used)
            .filter(|k| rows.iter().any(|r| &r.key == k))
            .or_else(|| (row != MAIN).then(|| SAME_AS_MAIN.to_string()));
        let at = TABS.iter().position(|(role, _)| *role == row).unwrap_or(0);
        self.set_flow(Some(Flow { row: row.to_string(), chosen: None }));
        // the full screen names the list, the tabs name the role; the inline list names the role
        let title = if cx.screens() { "Models".to_string() } else { format!("{} model", TABS[at].1) };
        open_menu(
            cx,
            "model",
            Menu {
                menu: SCREEN.into(),
                title,
                columns: MODEL_COLUMNS.map(String::from).to_vec(),
                rows,
                keys: vec![
                    menu_key("enter", "use"),
                    menu_key("ctrl+s", "this session"),
                    menu_key("ctrl+e", "effort"),
                    menu_key("esc", "close"),
                ],
                selected,
                search: None,
                tabs: TABS.iter().map(|(role, name)| MenuTab { label: (*name).into(), run: format!("model {role}") }).collect(),
                tab: at,
                ..Menu::default()
            },
        );
    }

    /// The Decision line `/model list` prints.
    pub(super) fn decision_line(&self, cx: &CommandCx<'_>) -> Option<String> {
        let data = self.data(cx).ok()?;
        let settings = self.settings(cx).ok()?;
        Some(decision_cells(cx, &settings, Self::reviewer_model(&data).as_deref()).join("  "))
    }

    /// A model typed after `/model`: the lead pick, with the scope still to choose.
    pub(super) fn pick_lead(&self, cx: &CommandCx<'_>, key: ModelKey) {
        self.set_flow(Some(Flow { row: MAIN.to_string(), chosen: Some(Some(key)) }));
        self.open_scope(cx, MAIN);
    }

    fn open_scope(&self, cx: &CommandCx<'_>, row: &str) {
        let mut menu = scope_menu(SCOPE, format!("Save the {} model: where", label(row)), "workflow.json");
        for r in &mut menu.rows {
            if r.key == "global" {
                r.key = "user".into();
                r.cells[0] = "user".into();
            }
        }
        open_menu(cx, "model", menu);
    }

    /// Applies a pick for this session only; the sentence to say.
    pub(super) fn apply_session(
        &self,
        cx: &CommandCx<'_>,
        row: &str,
        key: Option<ModelKey>,
    ) -> Result<String, String> {
        let name = label(row);
        if row == MAIN {
            let Some(key) = key else { return Err("Main has nothing to inherit from".into()) };
            let data = self.data(cx)?;
            let held = self.lock().from_main.clone();
            for r in data.iter().filter(|r| r.own.is_none() || held.contains(r.key)) {
                if let Some(role) = parse_role(r.key) {
                    cx.models().set_override(role, Some(key.clone()))?;
                    let mut state = self.lock();
                    state.sessions.insert(r.key.to_string(), key.to_string());
                    state.from_main.insert(r.key.to_string());
                }
            }
            return Ok(confirm::set("Main model", &key.to_string(), Scope::Session));
        }
        let Some(role) = parse_role(row) else {
            return Err(format!("{name} has no session pick; /model decision opens its settings"));
        };
        cx.models().set_override(role, key.clone())?;
        match key {
            Some(key) => {
                let mut state = self.lock();
                state.sessions.insert(row.to_string(), key.to_string());
                state.from_main.remove(row);
                drop(state);
                Ok(confirm::set(&format!("{name} model"), &key.to_string(), Scope::Session))
            }
            None => {
                let mut state = self.lock();
                state.sessions.remove(row);
                state.from_main.remove(row);
                drop(state);
                let saved = role_rows(&self.home, cx, &self.launch)?
                    .iter()
                    .any(|r| r.role == row && !r.models.is_empty());
                if saved {
                    Ok(format!("Cleared the {name} session pick; {name} uses its saved model"))
                } else {
                    Ok(confirm::inherits(name, "Main", Scope::Session))
                }
            }
        }
    }

    pub(super) async fn on_menu(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        match act.menu.as_str() {
            SCREEN => self.on_screen(act, cx),
            SCOPE => self.on_scope(act, cx),
            _ => {}
        }
    }

    /// The model the pressed row stands for: `Some(None)` for the row that clears the role.
    fn picked(act: &MenuAct, row: &str) -> Option<Option<ModelKey>> {
        match act.row.as_deref()? {
            SAME_AS_MAIN if row != MAIN => Some(None),
            text => parse_key(text).map(Some),
        }
    }

    fn on_screen(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let row = self.flow().map_or_else(|| MAIN.to_string(), |f| f.row);
        match act.key.as_str() {
            "enter" => {
                let Some(key) = Self::picked(act, &row) else { return };
                self.set_flow(Some(Flow { row: row.clone(), chosen: Some(key) }));
                self.open_scope(cx, &row);
            }
            "search" => {
                self.lock().query = act.input.clone().unwrap_or_default();
                self.open_list(cx, &row, None);
            }
            "s" | "ctrl+s" => {
                let Some(key) = Self::picked(act, &row) else { return };
                match self.apply_session(cx, &row, key) {
                    Ok(sentence) => say(cx, &sentence),
                    Err(e) => complain(cx, &e),
                }
                self.open_list(cx, &row, None);
            }
            "f" | "ctrl+e" => self.cycle_effort(cx, &row),
            _ => {}
        }
    }

    /// `f`: low, medium, high for the role's session pick.
    fn cycle_effort(&self, cx: &mut CommandCx<'_>, row: &str) {
        let name = label(row);
        let Some(role) = parse_role(row) else {
            return complain(cx, &format!("{name} has no effort level of its own; press ctrl+e on a role"));
        };
        let held = self.lock().sessions.get(row).and_then(|k| parse_key(k));
        let Some(key) = held.or_else(|| cx.models().current(role)) else {
            return complain(cx, &format!("{name} has no model yet; pick one first"));
        };
        if !cx.models().choices().iter().any(|c| c.key == key && c.reasoning) {
            return complain(cx, &format!("{key} takes no effort level"));
        }
        let effort = next_effort(cx.models().effort(role));
        let done = cx
            .models()
            .set_override(role, Some(key.clone()))
            .and_then(|()| cx.models().set_effort(role, Some(effort)));
        match done {
            Ok(()) => {
                self.lock().sessions.insert(row.to_string(), key.to_string());
                say(cx, &confirm::set(&format!("{name} effort"), effort.as_str(), Scope::Session));
                self.open_list(cx, row, Some(&key.to_string()));
            }
            Err(e) => complain(cx, &e),
        }
    }

    fn on_scope(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(flow) = self.flow() else { return };
        match (act.key.as_str(), act.row.as_deref()) {
            ("esc", _) => {
                close_menu(cx, SCOPE);
                self.open_list(cx, &flow.row, None);
            }
            ("enter", Some(scope @ ("project" | "user" | "global"))) => {
                let Some(chosen) = flow.chosen.clone() else { return };
                let target = if scope == "project" { Target::Project } else { Target::Global };
                close_menu(cx, SCOPE);
                self.save(cx, &flow.row, chosen, target);
                self.open_list(cx, &flow.row, None);
            }
            _ => {}
        }
    }

    fn dir(&self, cx: &CommandCx<'_>, target: Target) -> PathBuf {
        match target {
            Target::Project => cx.project().root.join(".teff"),
            Target::Global => self.home.root().to_path_buf(),
        }
    }

    /// Writes the pick as the row's model in one file and says one sentence.
    fn save(&self, cx: &mut CommandCx<'_>, row: &str, key: Option<ModelKey>, target: Target) {
        let name = label(row);
        let role = file_role(row);
        let scope = if target == Target::Project { Scope::Project } else { Scope::User };
        let value = key.as_ref().map_or_else(|| "the Main model".to_string(), ToString::to_string);
        let before = file_model(&self.dir(cx, target), role);
        let unchanged = before == key.as_ref().map(ToString::to_string) && !self.lock().sessions.contains_key(row);
        if unchanged {
            return say(cx, &confirm::kept(name, &value));
        }
        if let Err(e) = write_role(&self.home, cx, role, key.as_ref(), target) {
            return complain(cx, &e);
        }
        // the saved model takes over from a session pick of the same role
        if let Some(r) = parse_role(row) {
            let _ = cx.models().set_override(r, None);
        }
        let mut state = self.lock();
        state.sessions.remove(row);
        state.from_main.remove(row);
        drop(state);
        say(
            cx,
            &match &key {
                Some(k) => confirm::set(&format!("{name} model"), &k.to_string(), scope),
                None => confirm::inherits(name, "Main", scope),
            },
        );
        let others = files_setting(&self.home, cx, role);
        match (target, &key) {
            (Target::Global, _) if others.contains(&Target::Project) => {
                say(cx, &format!("The project file also sets {name} and still wins"));
            }
            (Target::Project, None) if others.contains(&Target::Global) => {
                say(cx, &format!("The user file also sets {name}, so {name} uses that model"));
            }
            _ => {}
        }
        applied(cx);
    }
}

// [SOT:models:row] One model as a row for both pickers: the whole name, the input price and the output price.
pub(crate) fn model_row(choice: &ModelChoice) -> MenuRow {
    let name = match &choice.variant {
        Some(variant) => format!("{} {variant}", choice.key.model),
        None => choice.key.model.clone(),
    };
    let (input, output) = price_cells(choice);
    let mut row = menu_row(&choice.key.to_string(), vec![name, input, output]);
    row.group = Some(choice.key.provider.clone());
    row.dim = !choice.has_key;
    let mut notes: Vec<String> = Vec::new();
    notes.push(window(choice.context));
    notes.push(choice.key.provider.clone());
    if let Some(read) = choice.price.as_ref().and_then(|p| p.cache_read) {
        notes.push(format!("cache read {}", price_text(read)));
    }
    if let Some(write) = choice.price.as_ref().and_then(|p| p.cache_write) {
        notes.push(format!("cache write {}", price_text(write)));
    }
    if choice.reasoning {
        notes.push("reasoning".into());
    }
    if !choice.tools {
        notes.push("no tools".into());
    }
    if choice.image_input {
        notes.push("images".into());
    }
    row.hint = (!notes.is_empty()).then(|| notes.join(", "));
    row
}

/// The two price cells of a model, in dollars per million tokens.
fn price_cells(choice: &ModelChoice) -> (String, String) {
    match &choice.price {
        None => (String::new(), String::new()),
        Some(p) if p.input == 0.0 && p.output == 0.0 => ("free".into(), "free".into()),
        Some(p) => (price_text(p.input), price_text(p.output)),
    }
}

/// A price in dollars: two decimals, three when under `$0.10`.
fn price_text(value: f64) -> String {
    if value < 0.10 {
        format!("${value:.3}")
    } else {
        format!("${value:.2}")
    }
}

/// The context window as people say it: `200k`, `1M`.
fn window(tokens: u64) -> String {
    match tokens {
        0 => "-".into(),
        t if t >= 1_000_000 && t.is_multiple_of(1_000_000) => format!("{}M", t / 1_000_000),
        t if t >= 1_000 => format!("{}k", t / 1_000),
        t => t.to_string(),
    }
}

/// The first model of `roles.<role>` in the workflow file under `dir`, if it sets one.
fn file_model(dir: &Path, role: &str) -> Option<String> {
    let (path, format) = config::layers::workflow_path(dir);
    let text = std::fs::read_to_string(path).ok()?;
    let list = match format {
        config::layers::Format::Json => serde_json::from_str::<Value>(&text).ok()?.get("roles")?.get(role)?.clone(),
        config::layers::Format::Toml => {
            let table = toml::from_str::<toml::Table>(&text).ok()?;
            serde_json::to_value(table).ok()?.get("agents")?.get(role)?.get("models")?.clone()
        }
    };
    list.as_array()?.first()?.as_str().map(String::from)
}

/// The decision source in use: an explicit `roles.judge` model, else the resolved source.
fn source_label(cx: &CommandCx<'_>, settings: &Settings) -> Option<String> {
    if let Some(first) = settings.workflow.judge_models().first() {
        return Some(first.to_string());
    }
    let state = cx.get::<SourceState>()?;
    state
        .in_use()
        .map(|c| c.label())
        .or_else(|| state.last().and_then(|r| r.chosen).map(|c| c.label()))
}

/// The Decision row: `Decision`, the mode and where it comes from, and the cascade.
fn decision_cells(cx: &CommandCx<'_>, settings: &Settings, reviewer: Option<&str>) -> Vec<String> {
    let judge = &settings.config.judge;
    let source = source_label(cx, settings);
    let cascade = if judge.cascade {
        format!("reviewer: {}", reviewer.unwrap_or("none"))
    } else {
        "reviewer: off".to_string()
    };
    let name = || "Decision".to_string();
    if judge.mode.as_str() == "off" {
        return vec![name(), "off".into(), cascade];
    }
    let Some(source) = source else {
        return vec![name(), "off".into(), "no source: press Enter to choose".into()];
    };
    vec![name(), format!("remote via {source}"), cascade]
}
