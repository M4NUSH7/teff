//! `/hooks`: the configured hooks and their last result in a menu; `a` adds one from a
//! template (event, command, scope) by appending a `[[hooks]]` entry to a `config.toml`.

use std::path::PathBuf;
use std::sync::Mutex;

use futures_util::future::BoxFuture;

use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_row, open_menu, say};
use super::registry::{Command, CommandSpec};
use crate::config::TeffHome;
use crate::engine::CommandCx;
use crate::hookrun::HookRunner;
use crate::protocol::{Menu, MenuAct, MenuEmpty, MenuPrompt, MenuRow, RowMark};

const HOOKS_MENU: &str = "hooks";
const TEMPLATE_MENU: &str = "hooks.template";
const SCOPE_MENU: &str = "hooks.scope";
const EMPTY_CLI: &str = "add a [[hooks]] entry to ~/.teff/config.toml; /settings hooks lists the keys";
const TIMEOUT_MS: i64 = 5000;

/// One starter hook: the row it shows and what it writes.
struct Template {
    id: &'static str,
    label: &'static str,
    event: &'static str,
    matcher: Option<&'static str>,
    command: &'static str,
}

// [SOT:hooks:template] The three starter hooks; `post_tool` matches the tool name, `pre_git` the git action (`commit`).
const TEMPLATES: [Template; 3] = [
    Template { id: "format", label: "Format after each edit", event: "post_tool", matcher: Some("edit"), command: "cargo fmt" },
    Template { id: "check", label: "Check before a commit", event: "pre_git", matcher: Some("commit"), command: "cargo check" },
    Template {
        id: "status",
        label: "Show git status when a session starts",
        event: "session_start",
        matcher: None,
        command: "git status --short",
    },
];

/// The template and command the flow holds between its steps.
struct Chosen {
    template: &'static Template,
    command: String,
}

pub struct Hooks {
    spec: CommandSpec,
    home: Option<TeffHome>,
    chosen: Mutex<Option<Chosen>>,
}

impl Hooks {
    pub fn new(home: TeffHome) -> Self {
        Hooks {
            spec: CommandSpec::new("hooks", "Hooks and their last result", "/hooks"),
            home: Some(home),
            chosen: Mutex::new(None),
        }
    }

    /// The user's `config.toml` in the session's home.
    fn user_config(&self) -> Option<PathBuf> {
        self.home.as_ref().map(TeffHome::config_toml)
    }
}

impl Default for Hooks {
    fn default() -> Self {
        Hooks {
            spec: CommandSpec::new("hooks", "Hooks and their last result", "/hooks"),
            home: None,
            chosen: Mutex::new(None),
        }
    }
}

fn project_config(cx: &CommandCx<'_>) -> PathBuf {
    cx.root().join(".teff").join("config.toml")
}

/// Appends a `[[hooks]]` table to the file at `path`, keeping every comment and key.
fn append_hook(path: &std::path::Path, t: &Template, command: &str) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    let hooks = doc
        .entry("hooks")
        .or_insert_with(|| toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| format!("`hooks` in {} is not a list of [[hooks]] tables", path.display()))?;
    let mut table = toml_edit::Table::new();
    table.insert("event", toml_edit::value(t.event));
    if let Some(m) = t.matcher {
        table.insert("match", toml_edit::value(m));
    }
    table.insert("run", toml_edit::value(command));
    table.insert("timeout_ms", toml_edit::value(TIMEOUT_MS));
    hooks.push(table);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(path, doc.to_string()).map_err(|e| format!("write {}: {e}", path.display()))
}

impl Hooks {
    fn chosen(&self) -> std::sync::MutexGuard<'_, Option<Chosen>> {
        self.chosen.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn open(&self, cx: &CommandCx<'_>) {
        let hooks = cx.get::<HookRunner>().map(|r| r.last()).unwrap_or_default();
        let rows: Vec<MenuRow> = hooks
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let mut row = menu_row(&i.to_string(), vec![h.event.as_str().to_string(), h.name.clone()]);
                if h.at != 0 {
                    row.mark = if h.ok { RowMark::On } else { RowMark::Fail };
                    row.hint = Some(format!("{} ms {}", h.ms, h.detail.as_deref().unwrap_or("")).trim_end().to_string());
                } else {
                    row.hint = Some("not run yet".to_string());
                }
                row
            })
            .collect();
        let empty = rows.is_empty().then(|| MenuEmpty {
            status: "No hooks yet.".into(),
            key: Some("a".into()),
            action: Some("Add one from a template".into()),
            cli: Some(EMPTY_CLI.into()),
        });
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: HOOKS_MENU.into(),
                title: "Hooks".into(),
                columns: vec!["event".into(), "hook".into()],
                rows,
                keys: vec![menu_key("a", "add from a template"), menu_key("esc", "close")],
                empty,
                ..Menu::default()
            },
        );
    }

    fn open_templates(&self, cx: &CommandCx<'_>) {
        *self.chosen() = None;
        let rows = TEMPLATES
            .iter()
            .map(|t| MenuRow {
                prompt: Some(MenuPrompt {
                    label: "command to run".into(),
                    initial: t.command.into(),
                    ..MenuPrompt::default()
                }),
                ..menu_row(t.id, vec![t.label.into(), t.event.into(), t.command.into()])
            })
            .collect();
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: TEMPLATE_MENU.into(),
                title: "Add a hook: pick a template".into(),
                columns: vec!["template".into(), "event".into(), "runs".into()],
                rows,
                keys: vec![menu_key("enter", "edit the command"), menu_key("esc", "back")],
                ..Menu::default()
            },
        );
    }

    fn on_template(&self, cx: &CommandCx<'_>, id: &str, command: Option<&str>) {
        let Some(template) = TEMPLATES.iter().find(|t| t.id == id) else { return };
        let command = command.unwrap_or(template.command).trim().to_string();
        if command.is_empty() {
            complain(cx, "A hook needs a command to run");
            return self.open_templates(cx);
        }
        *self.chosen() = Some(Chosen { template, command });
        let user = self.user_config().map_or_else(|| "~/.teff/config.toml".to_string(), |p| p.display().to_string());
        let rows = vec![
            menu_row("user", vec!["user".into(), user]),
            menu_row("project", vec!["project".into(), project_config(cx).display().to_string()]),
        ];
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: SCOPE_MENU.into(),
                title: "Add a hook: scope".into(),
                columns: vec!["scope".into(), "file".into()],
                rows,
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "cancel")],
                ..Menu::default()
            },
        );
    }

    fn on_scope(&self, cx: &mut CommandCx<'_>, scope: &str) {
        let Some(Chosen { template, command }) = self.chosen().take() else { return };
        let (path, scope) = match scope {
            "project" => (Some(project_config(cx)), Scope::Project),
            _ => (self.user_config(), Scope::User),
        };
        close_menu(cx, SCOPE_MENU);
        let Some(path) = path else {
            complain(cx, "Could not find the user config file");
            return self.open(cx);
        };
        match append_hook(&path, template, &command) {
            Ok(()) => {
                say(
                    cx,
                    &format!(
                        "Added a {} hook that runs {command} ({})",
                        template.event,
                        confirm::scope_phrase(scope)
                    ),
                );
                if scope == Scope::Project {
                    say(cx, confirm::TRUSTED_NOTE);
                }
                applied(cx);
            }
            Err(e) => complain(cx, &e),
        }
        self.open(cx);
    }
}

impl Command for Hooks {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.open(cx) })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match (act.menu.as_str(), act.key.as_str(), act.row.as_deref()) {
                (HOOKS_MENU, "a", _) => self.open_templates(cx),
                (TEMPLATE_MENU, "enter", Some(id)) => self.on_template(cx, id, act.input.as_deref()),
                (TEMPLATE_MENU, "esc", _) => self.open(cx),
                (SCOPE_MENU, "enter", Some(scope)) => self.on_scope(cx, scope),
                (SCOPE_MENU, "esc", _) => *self.chosen() = None,
                _ => {}
            }
        })
    }
}
