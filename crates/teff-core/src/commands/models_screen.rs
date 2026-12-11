//! The `/model` screen: Main, Orchestrator, Implementor, Worker, Reviewer, Utility and the
//! Decision row, where Enter saves with a scope and `s` applies to this session only.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;
use teff_provider::Effort;
use teff_provider::fallback::ModelKey;

use super::agent_config::{files_setting, role_rows, scope_menu};
use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_row, open_menu, say};
use super::model::{DEFAULT_ROLE, choice_columns, choice_rows, next_effort, parse_key, parse_role, write_role};
use super::registry::Registry;
use crate::config::{self, Settings, Target, TeffHome};
use crate::engine::CommandCx;
use crate::judge_source::SourceState;
use crate::protocol::{Menu, MenuAct, MenuPrompt, MenuRow};

const SCREEN: &str = "models";
const PICK: &str = "models.pick";
const SCOPE: &str = "models.scope";
const DECISION_MENU: &str = "models.decision";

/// The row of the pseudo-role `workflow.roles.default`.
pub(crate) const MAIN: &str = "main";
/// The row of the decision (judge) model.
pub(crate) const DECISION: &str = "decision";

/// The picker row that clears a role so it follows Main.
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
}

/// A pick in progress: the row, whether it is session-only, and the model once chosen.
#[derive(Clone)]
struct Flow {
    row: String,
    session: bool,
    chosen: Option<Option<ModelKey>>,
}

struct RowData {
    key: &'static str,
    label: &'static str,
    /// The row's own model: a session pick or the first model a file sets.
    own: Option<String>,
    set_in: String,
    effort: Option<Effort>,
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
        let project_dir = cx.project().root.join(".teff");
        let own = |key: &str| -> Option<(String, String)> {
            if let Some(model) = sessions.get(key) {
                return Some((model.clone(), "session".into()));
            }
            let row = roles.iter().find(|r| r.role == file_role(key))?;
            let first = row.models.first()?;
            Some((first.clone(), classify(&row.source, &project_dir)))
        };
        let main = own(MAIN).map(|(model, _)| model);
        Ok(ROWS[..6]
            .iter()
            .map(|(key, label)| {
                let found = own(key);
                let effective = found.as_ref().map(|(m, _)| m.clone()).or_else(|| main.clone());
                RowData {
                    key,
                    label,
                    set_in: found.as_ref().map_or_else(|| "-".to_string(), |(_, from)| from.clone()),
                    own: found.map(|(model, _)| model),
                    effort: parse_role(key).and_then(|r| cx.models().effort(r)),
                    effective,
                }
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

    /// Draws the screen with `selected` highlighted.
    pub(super) fn open(&self, cx: &CommandCx<'_>, selected: Option<&str>) {
        let data = match self.data(cx) {
            Ok(d) => d,
            Err(e) => return complain(cx, &e),
        };
        let mut rows: Vec<MenuRow> = data
            .iter()
            .map(|r| {
                let model = match (&r.own, r.key) {
                    (Some(m), _) => match r.effort {
                        Some(e) => format!("{m} · {}", e.as_str()),
                        None => m.clone(),
                    },
                    (None, MAIN) => "not set".to_string(),
                    (None, _) => "inherits Main".to_string(),
                };
                let mut row = menu_row(r.key, vec![r.label.to_string(), model, r.set_in.clone()]);
                row.dim = r.own.is_none();
                row
            })
            .collect();
        let cells = match self.settings(cx) {
            Ok(settings) => decision_cells(cx, &settings, Self::reviewer_model(&data).as_deref()),
            Err(e) => return complain(cx, &e),
        };
        rows.push(menu_row(DECISION, cells));
        open_menu(
            cx,
            "model",
            Menu {
                menu: SCREEN.into(),
                title: "Models".into(),
                columns: vec!["role".into(), "model".into(), "set in".into()],
                rows,
                keys: vec![
                    menu_key("enter", "change"),
                    menu_key("s", "this session"),
                    menu_key("f", "effort"),
                    menu_key("esc", "close"),
                ],
                footer: Some("Enter saves to the file you choose; s applies to this session only".into()),
                selected: selected.map(String::from),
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

    /// The model picker of a row; `session` applies the pick without saving.
    fn open_picker(&self, cx: &CommandCx<'_>, row: &str, session: bool) {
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
        let current = data.iter().find(|r| r.key == row).and_then(|r| r.own.clone());
        let effort = parse_role(row).and_then(|r| cx.models().effort(r));
        let mut rows = Vec::new();
        if row != MAIN {
            let mut cells = vec!["Use same as Main".to_string()];
            cells.resize(choice_columns().len(), String::new());
            rows.push(menu_row(SAME_AS_MAIN, cells));
        }
        rows.extend(choice_rows(&choices, effort));
        let name = label(row);
        let (title, footer) = if session {
            (format!("{name} model, this session only"), "Applies to this session only; dim: no key")
        } else {
            (format!("{name} model"), "Enter picks the model, then asks where to save it; dim: no key")
        };
        self.set_flow(Some(Flow { row: row.to_string(), session, chosen: None }));
        open_menu(
            cx,
            "model",
            Menu {
                menu: PICK.into(),
                title,
                columns: choice_columns(),
                rows,
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "back")],
                footer: Some(footer.into()),
                selected: current.or_else(|| (row != MAIN).then(|| SAME_AS_MAIN.to_string())),
                ..Menu::default()
            },
        );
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
            PICK => self.on_pick(act, cx),
            SCOPE => self.on_scope(act, cx),
            DECISION_MENU => self.on_decision(act, cx).await,
            _ => {}
        }
    }

    fn on_screen(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(row) = act.row.as_deref().and_then(row_for) else { return };
        match (act.key.as_str(), row) {
            ("enter", DECISION) => self.open_decision(cx, None),
            ("enter", row) => self.open_picker(cx, row, false),
            ("s", DECISION) => say(cx, "Decision settings are always saved; there is no session-only form"),
            ("s", row) => self.open_picker(cx, row, true),
            ("f", row) => self.cycle_effort(cx, row),
            _ => {}
        }
    }

    /// `f`: low, medium, high for the role's session pick.
    fn cycle_effort(&self, cx: &mut CommandCx<'_>, row: &str) {
        let name = label(row);
        let Some(role) = parse_role(row) else {
            return complain(cx, &format!("{name} has no effort level of its own; press f on a role"));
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
                self.open(cx, Some(row));
            }
            Err(e) => complain(cx, &e),
        }
    }

    fn on_pick(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(mut flow) = self.flow() else { return };
        match act.key.as_str() {
            "esc" => {
                self.set_flow(None);
                close_menu(cx, PICK);
                self.open(cx, Some(&flow.row));
            }
            "enter" => {
                let key = match act.row.as_deref() {
                    Some(SAME_AS_MAIN) if flow.row != MAIN => None,
                    Some(text) => match parse_key(text) {
                        Some(k) => Some(k),
                        None => return,
                    },
                    None => return,
                };
                close_menu(cx, PICK);
                if flow.session {
                    self.set_flow(None);
                    match self.apply_session(cx, &flow.row, key) {
                        Ok(sentence) => say(cx, &sentence),
                        Err(e) => complain(cx, &e),
                    }
                    return self.open(cx, Some(&flow.row));
                }
                flow.chosen = Some(key);
                self.set_flow(Some(flow.clone()));
                self.open_scope(cx, &flow.row);
            }
            _ => {}
        }
    }

    fn on_scope(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(flow) = self.flow() else { return };
        match (act.key.as_str(), act.row.as_deref()) {
            ("esc", _) => {
                close_menu(cx, SCOPE);
                self.open_picker(cx, &flow.row, false);
            }
            ("enter", Some(scope @ ("project" | "user" | "global"))) => {
                let Some(chosen) = flow.chosen.clone() else { return };
                let target = if scope == "project" { Target::Project } else { Target::Global };
                self.set_flow(None);
                close_menu(cx, SCOPE);
                self.save(cx, &flow.row, chosen, target);
                self.open(cx, Some(&flow.row));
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

    // [SOT:models:decision] The Decision submenu: mode, consent, cascade and the source.
    fn open_decision(&self, cx: &CommandCx<'_>, selected: Option<&str>) {
        let settings = match self.settings(cx) {
            Ok(s) => s,
            Err(e) => return complain(cx, &e),
        };
        let judge = &settings.config.judge;
        let choice_row = |key: &str, name: &str, now: &str, prompt: &str, choices: &[&str]| {
            let mut row = menu_row(key, vec![name.to_string(), now.to_string()]);
            row.prompt = Some(MenuPrompt {
                label: prompt.into(),
                initial: now.into(),
                secret: false,
                choices: choices.iter().map(|c| (*c).to_string()).collect(),
            });
            row
        };
        let yes = |on: bool, a: &'static str, b: &'static str| if on { a } else { b };
        let in_use = source_label(cx, &settings).unwrap_or_else(|| "none in use".into());
        let rows = vec![
            choice_row("mode", "Mode", judge.mode.as_str(), "Decision mode", &["auto", "remote", "off"]),
            choice_row(
                "consent",
                "Consent",
                yes(judge.any_consent(), "yes", "no"),
                "Decision questions may leave this machine",
                &["yes", "no"],
            ),
            choice_row(
                "cascade",
                "Reviewer cascade",
                yes(judge.cascade, "on", "off"),
                "Reviewer cascade",
                &["on", "off"],
            ),
            menu_row("source", vec!["Gateway".into(), format!("{} ({in_use})", judge.jev_gateway)]),
        ];
        open_menu(
            cx,
            "model",
            Menu {
                menu: DECISION_MENU.into(),
                title: "Decision model".into(),
                columns: vec!["setting".into(), "now".into()],
                rows,
                keys: vec![menu_key("enter", "change"), menu_key("esc", "back")],
                footer: Some("Decision settings are saved to the user file".into()),
                selected: selected.map(String::from),
                ..Menu::default()
            },
        );
    }

    async fn on_decision(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        match (act.key.as_str(), act.row.as_deref()) {
            ("esc", _) => {
                close_menu(cx, DECISION_MENU);
                self.open(cx, Some(DECISION));
            }
            ("enter", Some("source")) => {
                close_menu(cx, DECISION_MENU);
                let command = cx.get::<Registry>().and_then(|r| r.find("providers-decisions"));
                match command {
                    Some(command) => command.run("", cx).await,
                    None => say(cx, "Choose the source with: teff config judge.jev_gateway <id>"),
                }
            }
            ("enter", Some(row @ ("mode" | "consent" | "cascade"))) => {
                let Some(input) = act.input.as_deref().map(str::trim) else { return };
                let (keys, value, sentence): (&[&str], &str, String) = match (row, input) {
                    ("mode", v @ ("auto" | "remote" | "off")) => (
                        &["judge.mode"],
                        v,
                        confirm::set("Decision mode", v, Scope::User),
                    ),
                    ("consent", "yes") => (
                        &["judge.consent.google", "judge.consent.jev"],
                        "true",
                        format!("Decision questions may now leave this machine ({})", confirm::scope_phrase(Scope::User)),
                    ),
                    ("consent", "no") => (
                        &["judge.consent.google", "judge.consent.jev"],
                        "false",
                        format!("Decision questions no longer leave this machine ({})", confirm::scope_phrase(Scope::User)),
                    ),
                    ("cascade", v @ ("on" | "off")) => (
                        &["judge.cascade"],
                        if v == "on" { "true" } else { "false" },
                        format!("Turned the reviewer cascade {v} ({})", confirm::scope_phrase(Scope::User)),
                    ),
                    _ => return complain(cx, &format!("`{input}` is not one of the choices for {row}")),
                };
                let pairs: Vec<(&str, &str)> = keys.iter().map(|key| (*key, value)).collect();
                let written = Target::Global.set_all(&self.home, cx.project(), &pairs);
                match written {
                    Ok(_) => {
                        say(cx, &sentence);
                        applied(cx);
                    }
                    Err(e) => complain(cx, &e.to_string()),
                }
                self.open_decision(cx, Some(row));
            }
            _ => {}
        }
    }
}

/// `project` for a file under `<project>/.teff`, `default` for a built-in, else `user`.
fn classify(source: &str, project_dir: &Path) -> String {
    if source == "default" {
        "default".into()
    } else if Path::new(source).starts_with(project_dir) {
        "project".into()
    } else {
        "user".into()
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

/// The Decision row: `Decision`, the mode and where it comes from, consent and the cascade.
fn decision_cells(cx: &CommandCx<'_>, settings: &Settings, reviewer: Option<&str>) -> Vec<String> {
    let judge = &settings.config.judge;
    let source = source_label(cx, settings);
    let consent = judge.any_consent();
    let cascade = if judge.cascade {
        format!("reviewer: {}", reviewer.unwrap_or("none"))
    } else {
        "reviewer: off".to_string()
    };
    let detail = format!("consent: {}; {cascade}", if consent { "yes" } else { "not given" });
    let name = || "Decision".to_string();
    if judge.mode.as_str() == "off" {
        return vec![name(), "off".into(), detail];
    }
    if source.is_none() && !consent {
        return vec![name(), "off".into(), "no source: press Enter to choose".into()];
    }
    let mode = match (consent, source) {
        (false, _) => "off: no consent".to_string(),
        (true, Some(source)) => format!("remote via {source}"),
        (true, None) => "off: no source".to_string(),
    };
    vec![name(), mode, detail]
}
