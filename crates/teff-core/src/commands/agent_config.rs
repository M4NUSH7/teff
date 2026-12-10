//! `/agent-config` and `/agent-config-<role>`: one row per agent type with its model list;
//! `d` makes a role inherit, `c` customizes it at project or global scope. `/workflow`
//! (`05-workflow/01-roles-routing`) reuses [`rows`].

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::config_menu::short_source;
use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_row, open_menu, say};
use super::model::{DEFAULT_ROLE, choice_columns, choice_rows, parse_key, write_role};
use super::registry::{Command, CommandSpec};
use crate::config::{self, Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuRow};

pub const AGENT_MENU: &str = "agent-config";
const SCOPE_MENU: &str = "agent-config.scope";
const MODEL_MENU: &str = "agent-config.model";

/// The agent types, then the default they inherit.
pub const AGENT_ROLES: [&str; 6] =
    ["orchestrator", "implementor", "worker", "reviewer", "utility", DEFAULT_ROLE];

/// Where an empty role takes its models from, nearest first (`Workflow::models_for`).
fn inherits_from(role: &str) -> &'static [&'static str] {
    match role {
        "orchestrator" => &["implementor", DEFAULT_ROLE],
        "utility" => &["worker", DEFAULT_ROLE],
        DEFAULT_ROLE => &[],
        _ => &[DEFAULT_ROLE],
    }
}

/// One role as the files set it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleRow {
    pub role: String,
    /// `provider/model` entries as set; empty when the role inherits.
    pub models: Vec<String>,
    /// The file that sets it, `default` when none does.
    pub source: String,
}

/// Every role of [`AGENT_ROLES`], read from the files now.
pub fn role_rows(
    home: &TeffHome,
    cx: &CommandCx<'_>,
    launch: &Path,
) -> Result<Vec<RoleRow>, String> {
    let (settings, sources) = config::load_with_sources(home, cx.project(), cx.library(), launch)
        .map_err(|e| e.to_string())?;
    let leaves = config::leaves(&settings, &sources);
    Ok(AGENT_ROLES
        .iter()
        .map(|role| {
            let key = format!("workflow.roles.{role}");
            let leaf = leaves.iter().find(|l| l.key == key);
            let models = leaf
                .and_then(|l| l.value.as_array())
                .map(|items| items.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            RoleRow {
                role: (*role).to_string(),
                models,
                source: leaf.map_or_else(|| "default".into(), |l| l.source.clone()),
            }
        })
        .collect())
}

/// The menu rows: `role`, its models or `(inherits {from})` dim, and the file that sets it.
pub fn rows(roles: &[RoleRow], root: &Path) -> Vec<MenuRow> {
    roles
        .iter()
        .map(|r| {
            if !r.models.is_empty() {
                return menu_row(&r.role, vec![r.role.clone(), r.models.join(", "), short_source(&r.source, root)]);
            }
            let from = inherits_from(&r.role).iter().find(|from| {
                roles.iter().any(|o| o.role == **from && !o.models.is_empty())
            });
            let text = match from {
                Some(from) => format!("(inherits {from})"),
                None if r.role == DEFAULT_ROLE => "(none)".to_string(),
                None => format!("(inherits {DEFAULT_ROLE}: none)"),
            };
            let mut row = menu_row(&r.role, vec![r.role.clone(), text, "-".into()]);
            row.dim = true;
            row
        })
        .collect()
}

/// The workflow files that set `workflow.roles.<role>` to a non-empty list: project first, then global.
pub(crate) fn files_setting(home: &TeffHome, cx: &CommandCx<'_>, role: &str) -> Vec<Target> {
    let sets = |dir: &Path| -> bool {
        let (path, format) = config::layers::workflow_path(dir);
        let Ok(text) = std::fs::read_to_string(path) else { return false };
        let list = match format {
            config::layers::Format::Json => serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("roles")?.get(role).cloned()),
            config::layers::Format::Toml => toml::from_str::<toml::Table>(&text)
                .ok()
                .and_then(|t| serde_json::to_value(t).ok())
                .and_then(|v| v.get("agents")?.get(role)?.get("models").cloned()),
        };
        list.and_then(|l| l.as_array().map(|a| !a.is_empty())).unwrap_or(false)
    };
    [
        (cx.project().root.join(".teff"), Target::Project),
        (home.root().to_path_buf(), Target::Global),
    ]
    .into_iter()
    .filter(|(dir, _)| sets(dir))
    .map(|(_, t)| t)
    .collect()
}

/// The scope picker: rows `project` and `global`, each with the `file` it writes under
/// `<project>/.teff/` or `~/.teff/`; `enter` chooses, `esc` goes back. `/cache` shares it.
pub(crate) fn scope_menu(menu: &str, title: String, file: &str) -> Menu {
    Menu {
        menu: menu.into(),
        title,
        columns: vec!["scope".into(), "file".into()],
        rows: vec![
            menu_row("project", vec!["project".into(), format!("<project>/.teff/{file}")]),
            menu_row("global", vec!["global".into(), format!("~/.teff/{file}")]),
        ],
        keys: vec![menu_key("enter", "choose"), menu_key("esc", "back")],
        footer: None,
        selected: Some("project".into()),
        ..Menu::default()
    }
}

/// A customize in progress: the role, then the scope once picked.
#[derive(Clone, Debug)]
struct Flow {
    role: String,
    target: Option<Target>,
}

pub struct AgentConfig {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    /// `/agent-config-<role>`: that row selected and its customize started.
    role: Option<&'static str>,
    flow: Mutex<Option<Flow>>,
}

impl AgentConfig {
    /// `/agent-config`.
    pub fn new(home: TeffHome, launch: PathBuf) -> Self {
        AgentConfig {
            spec: CommandSpec::new(
                "agent-config",
                "Each agent type's model: inherit or customize",
                "/agent-config",
            ),
            home,
            launch,
            role: None,
            flow: Mutex::new(None),
        }
    }

    /// `/agent-config-<role>`.
    pub fn for_role(home: TeffHome, launch: PathBuf, role: &'static str) -> Self {
        AgentConfig {
            spec: CommandSpec::new(
                &format!("agent-config-{role}"),
                &format!("Customize the {role} model"),
                &format!("/agent-config-{role}"),
            ),
            home,
            launch,
            role: Some(role),
            flow: Mutex::new(None),
        }
    }

    fn set_flow(&self, flow: Option<Flow>) {
        *self.flow.lock().unwrap_or_else(|p| p.into_inner()) = flow;
    }

    fn flow(&self) -> Option<Flow> {
        self.flow.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn roles(&self, cx: &CommandCx<'_>) -> Option<Vec<RoleRow>> {
        match role_rows(&self.home, cx, &self.launch) {
            Ok(r) => Some(r),
            Err(e) => {
                complain(cx, &format!("cannot read the settings: {e}"));
                None
            }
        }
    }

    fn open(&self, cx: &CommandCx<'_>, selected: Option<String>) {
        let Some(roles) = self.roles(cx) else { return };
        let root = cx.project().root.clone();
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: AGENT_MENU.into(),
                title: "Agent models".into(),
                columns: vec!["agent".into(), "model".into(), "source".into()],
                rows: rows(&roles, &root),
                keys: vec![
                    menu_key("c", "customize"),
                    menu_key("d", "inherit"),
                    menu_key("esc", "close"),
                ],
                footer: Some("an agent without its own model uses the one it inherits".into()),
                selected,
                ..Menu::default()
            },
        );
    }

    /// `c`: the scope picker for `role`.
    fn customize(&self, cx: &CommandCx<'_>, role: &str) {
        self.set_flow(Some(Flow {
            role: role.to_string(),
            target: None,
        }));
        open_menu(cx, &self.spec.name, scope_menu(SCOPE_MENU, format!("Customize {role}: where"), "workflow.json"));
    }

    /// After the scope: the model picker.
    fn pick_model(&self, cx: &CommandCx<'_>, flow: &Flow) {
        let choices = cx.models().picker_choices();
        for notice in cx.models().take_picker_notices() {
            say(cx, &notice);
        }
        if choices.is_empty() {
            self.set_flow(None);
            complain(cx, "no models to pick from; add a provider with /provider add <id>");
            return self.open(cx, Some(flow.role.clone()));
        }
        let scope = match flow.target {
            Some(Target::Project) => "project",
            _ => "global",
        };
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: MODEL_MENU.into(),
                title: format!("Customize {} ({scope}): model", flow.role),
                columns: choice_columns(),
                rows: choice_rows(&choices, None),
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "back")],
                footer: Some("dim: no key for the provider".into()),
                selected: None,
                ..Menu::default()
            },
        );
    }

    /// `d`: clears the role in every file that sets it, so it inherits whichever file won.
    fn inherit(&self, cx: &mut CommandCx<'_>, role: &str) {
        let targets = files_setting(&self.home, cx, role);
        if targets.is_empty() {
            say(cx, &confirm::kept(&confirm::role(role), "the Main model"));
            return self.open(cx, Some(role.to_string()));
        }
        let mut cleared = false;
        for target in targets {
            match write_role(&self.home, cx, role, None, target) {
                Ok(_) => {
                    say(cx, &confirm::inherits(&confirm::role(role), "Main", Scope::from(target)));
                    cleared = true;
                }
                Err(e) => complain(cx, &e),
            }
        }
        if cleared {
            applied(cx);
        }
        self.open(cx, Some(role.to_string()));
    }

    fn on_scope(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(mut flow) = self.flow() else { return };
        match (act.key.as_str(), act.row.as_deref()) {
            ("enter", Some(scope @ ("project" | "global"))) => {
                flow.target = Some(if scope == "project" { Target::Project } else { Target::Global });
                self.set_flow(Some(flow.clone()));
                close_menu(cx, SCOPE_MENU);
                self.pick_model(cx, &flow);
            }
            ("esc", _) => {
                self.set_flow(None);
                self.open(cx, Some(flow.role));
            }
            _ => {}
        }
    }

    fn on_model(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(flow) = self.flow() else { return };
        match act.key.as_str() {
            "enter" => {
                let Some(key) = act.row.as_deref().and_then(parse_key) else { return };
                let target = flow.target.unwrap_or(Target::Global);
                match write_role(&self.home, cx, &flow.role, Some(&key), target) {
                    Ok(_) => {
                        say(cx, &confirm::set(&confirm::role_model(&flow.role), &key.to_string(), Scope::from(target)));
                        applied(cx);
                    }
                    Err(e) => complain(cx, &e),
                }
                self.set_flow(None);
                close_menu(cx, MODEL_MENU);
                self.open(cx, Some(flow.role));
            }
            "esc" => {
                self.set_flow(None);
                self.open(cx, Some(flow.role));
            }
            _ => {}
        }
    }
}

impl Command for AgentConfig {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.set_flow(None);
            self.open(cx, self.role.map(String::from));
            if let Some(role) = self.role {
                self.customize(cx, role);
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match act.menu.as_str() {
                SCOPE_MENU => self.on_scope(act, cx),
                MODEL_MENU => self.on_model(act, cx),
                AGENT_MENU => {
                    let Some(role) = act.row.clone() else { return };
                    match act.key.as_str() {
                        "c" => self.customize(cx, &role),
                        "d" => self.inherit(cx, &role),
                        _ => {}
                    }
                }
                _ => {}
            }
        })
    }
}
