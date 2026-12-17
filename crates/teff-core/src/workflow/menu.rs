//! `/workflow` and `/workflow-global`: the merged workflow as a menu; `e` edits a scalar, `enter`
//! on a role opens its model list (add from reachable models, remove, move).

use std::path::PathBuf;
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;
use teff_provider::probe::{CAPABILITIES_FILE, CapabilityFile};

use crate::commands::confirm::{self, TRUSTED_NOTE};
use crate::commands::{
    Command, CommandSpec, applied, complain, menu_key, menu_key_prompt, menu_row, open_menu, say, settings_first, settings_units,
};
use crate::config::rules;
use crate::config::{self, Leaf, Target, TeffHome};
use crate::engine::CommandCx;
use crate::models::ModelChoice;
use crate::protocol::{Menu, MenuAct, MenuPrompt, MenuRow, RowMark};

/// What a group of keys is called on the screen, by its first segment below `workflow.`.
fn group_name(segment: &str) -> &'static str {
    match segment {
        "roles" => "Models",
        "effort" => "Effort",
        "routing" => "Routing",
        "gate" => "Gate",
        "subagents" => "Subagents",
        "review" => "Review",
        "checks" => "Checks",
        "git" => "Git",
        "output_style" => "Output",
        "budget" => "Budget",
        _ => "MCP",
    }
}

/// The keys the menu lists, by their first segment below `workflow.`.
const GROUPS: [&str; 11] =
    ["roles", "effort", "routing", "gate", "subagents", "review", "checks", "git", "output_style", "budget", "mcp"];

pub struct WorkflowCommand {
    spec: CommandSpec,
    id: &'static str,
    target: Target,
    home: TeffHome,
    launch: PathBuf,
    /// The role whose list is open.
    role: Mutex<Option<String>>,
}

impl WorkflowCommand {
    /// `/workflow`: writes `<root>/.teff/workflow.json`.
    pub fn project(home: TeffHome, launch: PathBuf) -> Self {
        let spec = CommandSpec::new("workflow", "Edit roles, routing, gate and checks for this project", "/workflow");
        Self { spec, id: "workflow", target: Target::Project, home, launch, role: Mutex::new(None) }
    }

    /// `/workflow-global`: writes `~/.teff/workflow.json`.
    pub fn global(home: TeffHome, launch: PathBuf) -> Self {
        let spec = CommandSpec::new("workflow-global", "Edit roles, routing, gate and checks for all projects", "/workflow-global");
        Self { spec, id: "workflow-global", target: Target::Global, home, launch, role: Mutex::new(None) }
    }

    fn menu_id(&self, part: &str) -> String {
        format!("{}.{part}", self.id)
    }

    fn set_role(&self, role: Option<String>) {
        *self.role.lock().unwrap_or_else(|p| p.into_inner()) = role;
    }

    fn open_role(&self) -> Option<String> {
        self.role.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn leaves(&self, cx: &CommandCx<'_>) -> Result<(config::Settings, Vec<Leaf>), String> {
        let (settings, sources) = config::load_with_sources(&self.home, cx.project(), cx.library(), &self.launch)
            .map_err(|e| e.to_string())?;
        let leaves = config::leaves(&settings, &sources);
        Ok((settings, leaves))
    }

    fn file(&self, cx: &CommandCx<'_>) -> PathBuf {
        let dir = match self.target {
            Target::Global => self.home.root().to_path_buf(),
            Target::Project => cx.project().root.join(".teff"),
        };
        config::layers::workflow_path(&dir).0
    }

    fn open_main(&self, cx: &CommandCx<'_>, selected: Option<String>, note: Option<String>) {
        let (_, leaves) = match self.leaves(cx) {
            Ok(loaded) => loaded,
            Err(e) => return complain(cx, &format!("cannot read the settings: {e}")),
        };
        let rows: Vec<MenuRow> = leaves
            .iter()
            .filter_map(|l| {
                let rest = l.key.strip_prefix("workflow.")?;
                let first = rest.split('.').next()?;
                GROUPS.contains(&first).then_some((first, l))
            })
            .map(|(first, l)| {
                let mut row = settings_first::setting_row(&settings_first::plain_name(&l.key), l, false);
                row.group = Some(group_name(first).to_string());
                row.dim = l.source == "default";
                row
            })
            .collect();
        let place = if self.target == Target::Global { "for all projects" } else { "for this project" };
        let footer = note.unwrap_or_else(|| format!("Changes are saved {place}"));
        let prompt = MenuPrompt { label: "{cell:0}".into(), initial: "{cell:1}".into(), secret: false, ..MenuPrompt::default() };
        open_menu(
            cx,
            self.id,
            Menu {
                menu: self.id.into(),
                title: if self.target == Target::Global { "Workflow (global)" } else { "Workflow" }.into(),
                columns: Vec::new(),
                rows,
                keys: vec![
                    menu_key_prompt("e", "type a value", prompt),
                    menu_key("enter", "change"),
                    menu_key("esc", "close"),
                ],
                footer: Some(footer),
                selected,
                ..Menu::default()
            },
        );
    }

    /// Writes `key`, reloads the session and says what happened.
    fn write(&self, cx: &mut CommandCx<'_>, key: &str, value: &str) -> bool {
        let value = settings_first::stored(key, value);
        let value = match settings_units::parse(key, &value) {
            Ok(Value::Number(n)) => n.to_string(),
            _ => value,
        };
        let value = value.as_str();
        let typed = serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.into()));
        let checked = rules::check(key, &typed)
            .or_else(|first| rules::check(key, &Value::String(value.into())).map_err(|_| first));
        if let Err(e) = checked {
            complain(cx, &e);
            return false;
        }
        match config::set(&self.home, cx.project(), key, value, self.target) {
            Ok(_) => {
                let shown = settings_first::value_text(key, &rules::display_value(key, typed));
                let label = settings_first::plain_name(key);
                let sentence = if key.starts_with("workflow.roles.") {
                    confirm::set(&label, &shown, self.target.into())
                } else {
                    confirm::saved(&label, &shown, self.target.into(), !is_live(key))
                };
                say(cx, &sentence);
                if self.target == Target::Project && config::is_trusted_surface(key) {
                    say(cx, TRUSTED_NOTE);
                }
                applied(cx);
                true
            }
            Err(e) => {
                complain(cx, &e.to_string());
                false
            }
        }
    }

    fn models_of(&self, cx: &CommandCx<'_>, role: &str) -> Vec<String> {
        let key = format!("workflow.roles.{role}");
        self.leaves(cx)
            .ok()
            .and_then(|(_, leaves)| leaves.into_iter().find(|l| l.key == key))
            .and_then(|l| l.value.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()))
            .unwrap_or_default()
    }

    fn open_roles(&self, cx: &CommandCx<'_>, role: &str, selected: Option<String>) {
        let models = self.models_of(cx, role);
        let rows = models
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let mut row = menu_row(m, vec![m.clone()]);
                row.hint = Some(if i == 0 { "used first".to_string() } else { "used when the one above fails".to_string() });
                row.mark = if i == 0 { RowMark::On } else { RowMark::None };
                row
            })
            .collect();
        let footer = if models.is_empty() { Some(empty_hint(cx, self, role)) } else { None };
        self.set_role(Some(role.to_string()));
        open_menu(
            cx,
            self.id,
            Menu {
                menu: self.menu_id("role"),
                title: format!("{role} models"),
                columns: Vec::new(),
                rows,
                keys: vec![
                    menu_key("a", "add"),
                    menu_key("d", "remove"),
                    menu_key("u", "move up"),
                    menu_key("j", "move down"),
                    menu_key("esc", "back"),
                ],
                footer,
                selected,
                ..Menu::default()
            },
        );
    }

    fn open_add(&self, cx: &CommandCx<'_>, role: &str) {
        let have = self.models_of(cx, role);
        let caps = CapabilityFile::load(&self.home.cache().join(CAPABILITIES_FILE));
        let choices = cx.models().picker_choices();
        for notice in cx.models().take_picker_notices() {
            say(cx, &notice);
        }
        let rows: Vec<_> = reachable(&choices, &caps)
            .into_iter()
            .filter(|m| !have.contains(m))
            .map(|m| menu_row(&m, vec![m.clone()]))
            .collect();
        let footer = rows.is_empty().then(|| "no more reachable models; add a provider key with /provider add <id>".to_string());
        open_menu(
            cx,
            self.id,
            Menu {
                menu: self.menu_id("add"),
                title: format!("add to {role}"),
                columns: Vec::new(),
                rows,
                keys: vec![menu_key("enter", "add"), menu_key("esc", "back")],
                footer,
                selected: None,
                ..Menu::default()
            },
        );
    }

    fn write_models(&self, cx: &mut CommandCx<'_>, role: &str, models: &[String]) -> bool {
        let list = serde_json::to_string(models).expect("strings serialise");
        self.write(cx, &format!("workflow.roles.{role}"), &list)
    }

    fn on_main(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(key) = act.row.clone() else { return };
        match act.key.as_str() {
            "e" => {
                if let Some(value) = act.input.as_deref() {
                    self.write(cx, &key, value.trim());
                    self.open_main(cx, Some(key), None);
                }
            }
            "enter" => match (act.input.as_deref(), key.strip_prefix("workflow.roles.")) {
                (Some(value), _) => {
                    self.write(cx, &key, value.trim());
                    self.open_main(cx, Some(key), None);
                }
                (None, Some(role)) => self.open_roles(cx, role, None),
                (None, None) => self.open_main(cx, Some(key), Some("Press e to type a value".into())),
            },
            _ => {}
        }
    }

    fn on_role(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(role) = self.open_role() else { return };
        if act.key == "esc" {
            self.set_role(None);
            return self.open_main(cx, Some(format!("workflow.roles.{role}")), None);
        }
        if act.key == "a" {
            return self.open_add(cx, &role);
        }
        let Some(model) = act.row.clone() else { return };
        let mut models = self.models_of(cx, &role);
        let Some(at) = models.iter().position(|m| *m == model) else { return };
        match act.key.as_str() {
            "d" => {
                models.remove(at);
            }
            "u" if at > 0 => models.swap(at, at - 1),
            "j" if at + 1 < models.len() => models.swap(at, at + 1),
            _ => return,
        }
        self.write_models(cx, &role, &models);
        self.open_roles(cx, &role, Some(model));
    }

    fn on_add(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(role) = self.open_role() else { return };
        match (act.key.as_str(), act.row.clone()) {
            ("enter", Some(model)) => {
                let mut models = self.models_of(cx, &role);
                if !models.contains(&model) {
                    models.push(model.clone());
                    self.write_models(cx, &role, &models);
                }
                self.open_roles(cx, &role, Some(model));
            }
            ("esc", _) => self.open_roles(cx, &role, None),
            _ => {}
        }
    }
}

impl Command for WorkflowCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.set_role(None);
            self.open_main(cx, None, None);
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match act.menu.strip_prefix(self.id) {
                Some("") => self.on_main(act, cx),
                Some(".role") => self.on_role(act, cx),
                Some(".add") => self.on_add(act, cx),
                _ => {}
            }
        })
    }
}

/// `provider/model` of every model a role list may take: its provider has a key (environment or
/// keychain) or runs locally, and a conclusive capability record, when there is one, says tools.
pub fn reachable(choices: &[ModelChoice], caps: &CapabilityFile) -> Vec<String> {
    choices
        .iter()
        .filter(|c| c.has_key)
        .filter(|c| {
            caps.get(&c.key.provider, &c.key.model)
                .filter(|r| r.conclusive())
                .is_none_or(|r| r.tool_calls)
        })
        .map(|c| c.key.to_string())
        .collect()
}

/// The ADR 0001 hint for an empty role, or where the role takes its models from.
fn empty_hint(cx: &CommandCx<'_>, me: &WorkflowCommand, role: &str) -> String {
    let as_role = match role {
        "orchestrator" => Some(config::Role::Orchestrator),
        "implementor" => Some(config::Role::Implementor),
        "worker" => Some(config::Role::Worker),
        "reviewer" => Some(config::Role::Reviewer),
        "utility" => Some(config::Role::Utility),
        _ => None,
    };
    let Some(settings) = me.leaves(cx).ok().map(|(s, _)| s) else {
        return "no model is set for this role".into();
    };
    match as_role.map(|r| settings.workflow.models_for(r)) {
        Some(Ok(list)) => {
            let names: Vec<String> = list.iter().map(ToString::to_string).collect();
            format!("empty: uses {}", names.join(", "))
        }
        Some(Err(none)) => none.hint,
        None => "no default model is set; roles without a list need one (press a)".into(),
    }
}

/// Whether the running session reads `key` again on a reload: the roles, the effort and the agents.
fn is_live(key: &str) -> bool {
    ["workflow.roles", "workflow.effort", "workflow.agents"].iter().any(|p| key == *p || key.strip_prefix(p).is_some_and(|r| r.starts_with('.')))
}
