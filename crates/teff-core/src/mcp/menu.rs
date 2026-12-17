//! `/mcp` (plan section 15 menu): servers with source and state; `space` toggles one, `enter`
//! lists its tools; there `a`, `k`, `d` set allow, ask, deny. Every change is written back to
//! the server's source file. With no server the menu offers the add flow (command or URL,
//! name, scope); `/mcp remove NAME` asks first.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;

use super::defs::{AddRequest, ServerSource, add_server, remove_server, setting_name};
use super::hub::{McpHub, ServerState};
use crate::commands::confirm::{self, Scope};
use crate::commands::{
    Command, CommandSpec, applied, close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say,
};
use crate::config::TeffHome;
use crate::engine::CommandCx;
use crate::policy::McpSetting;
use crate::protocol::{Menu, MenuAct, MenuEmpty, MenuPrompt, MenuRow};

pub const SERVERS_MENU: &str = "mcp";
pub const TOOLS_MENU: &str = "mcp.tools";
const ADD_COMMAND: &str = "mcp.add.command";
const ADD_NAME: &str = "mcp.add.name";
const ADD_SCOPE: &str = "mcp.add.scope";
const REMOVE_MENU: &str = "mcp.remove";
const ADD_CLI: &str = "teff mcp add <name> --command <cmd>";
const USAGE: &str = "/mcp [list | add | remove NAME]";

/// A server the hub did not load, added through the flow this session.
struct Added {
    name: String,
    kind: ServerSource,
}

/// The add flow between its steps: what step 1 gave, and the name step 2 gave.
#[derive(Clone, Default)]
struct Pending {
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    name: String,
}

/// What this session changed that the hub, which reads the files once at open, does not know.
#[derive(Default)]
struct Changes {
    added: Vec<Added>,
    removed: Vec<String>,
    pending: Option<Pending>,
}

pub struct McpCommand {
    spec: CommandSpec,
    hub: Arc<McpHub>,
    /// Where the add flow writes server files.
    home: TeffHome,
    /// The server whose tools are open.
    server: Mutex<Option<String>>,
    changes: Mutex<Changes>,
}

fn scope_of(kind: ServerSource) -> Scope {
    match kind {
        ServerSource::Global => Scope::User,
        ServerSource::Project | ServerSource::McpJson => Scope::Project,
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// `text` with every character a server name may not hold turned into `-`.
fn sanitize(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        let c = if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' };
        if c != '-' || !out.ends_with('-') {
            out.push(c);
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "server".into() } else { out.into() }
}

/// The name offered for step 2: the host of a URL, else the last path segment of the command
/// without its extension.
fn default_name(pending: &Pending) -> String {
    if let Some(url) = &pending.url {
        let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
        return sanitize(host);
    }
    let command = pending.command.as_deref().unwrap_or("");
    let file = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let stem = file.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map_or(file, |(s, _)| s);
    sanitize(stem)
}

/// Step 1's text: `http://` or `https://` is a URL server, anything else a stdio command
/// split at spaces into command and arguments.
fn parse_target(text: &str) -> Option<Pending> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with("http://") || text.starts_with("https://") {
        return Some(Pending { url: Some(text.to_string()), ..Pending::default() });
    }
    let mut words = text.split_whitespace().map(str::to_string);
    Some(Pending { command: words.next(), args: words.collect(), ..Pending::default() })
}

fn prompt(label: &str, initial: &str) -> MenuPrompt {
    MenuPrompt { label: label.into(), initial: initial.into(), ..MenuPrompt::default() }
}

impl McpCommand {
    pub fn new(hub: Arc<McpHub>, home: TeffHome) -> Self {
        McpCommand {
            spec: CommandSpec::new("mcp", "MCP servers: add, remove, toggle them, set tool permissions", USAGE)
                .with_args(&["list", "add", "remove"]),
            hub,
            home,
            server: Mutex::new(None),
            changes: Mutex::new(Changes::default()),
        }
    }

    fn set_server(&self, s: Option<String>) {
        *self.server.lock().unwrap_or_else(|p| p.into_inner()) = s;
    }

    fn server(&self) -> Option<String> {
        self.server.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn changes(&self) -> std::sync::MutexGuard<'_, Changes> {
        self.changes.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The servers listed: the hub's, less the ones removed, plus the ones added this session.
    fn listed(&self) -> Vec<(String, ServerSource, String)> {
        let changes = self.changes();
        let mut out: Vec<(String, ServerSource, String)> = self
            .hub
            .servers()
            .into_iter()
            .filter(|(d, _)| {
                !changes.removed.contains(&d.name) && !changes.added.iter().any(|a| a.name == d.name)
            })
            .map(|(d, s)| (d.name, d.kind, s.label()))
            .collect();
        out.extend(
            changes
                .added
                .iter()
                .map(|a| (a.name.clone(), a.kind, "added; connects at the next start".to_string())),
        );
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn open_servers(&self, cx: &CommandCx<'_>, selected: Option<String>) {
        let rows = self
            .listed()
            .into_iter()
            .map(|(name, kind, state)| {
                let mut row = menu_row(&name, vec![name.clone(), kind.label().into(), state]);
                row.control = self.hub.def(&name).map(|d| crate::commands::controls::toggle(d.enabled, "space"));
                row
            })
            .collect::<Vec<_>>();
        let add = menu_key_prompt("a", "add", prompt("command or URL", ""));
        // [SOT:mcp:add] No server: one status line, the add key, the real CLI line, nothing else.
        let (keys, empty, footer) = if rows.is_empty() {
            let empty = MenuEmpty {
                status: "No MCP servers yet.".into(),
                key: Some("a".into()),
                action: Some("Add a server".into()),
                cli: Some(ADD_CLI.into()),
            };
            (vec![add, menu_key("esc", "close")], Some(empty), None)
        } else {
            let keys = vec![menu_key("space", "toggle"), menu_key("enter", "tools"), add, menu_key("esc", "close")];
            let footer = self.hub.warnings().join("; ");
            (keys, None, (!footer.is_empty()).then_some(footer))
        };
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: SERVERS_MENU.into(),
                title: "MCP servers".into(),
                columns: vec!["server".into(), "source".into(), "state".into()],
                rows,
                keys,
                footer,
                selected,
                empty,
                ..Menu::default()
            },
        );
    }

    fn open_tools(&self, cx: &CommandCx<'_>, server: &str, selected: Option<String>) {
        self.set_server(Some(server.to_string()));
        let rows = self
            .hub
            .tool_rows(server)
            .into_iter()
            .map(|(name, setting, tags)| menu_row(&name, vec![name.clone(), setting.into(), tags.join(", ")]))
            .collect::<Vec<_>>();
        let waiting = match self.hub.state(server) {
            Some(ServerState::Connected { .. }) | None => None,
            Some(state) => Some(format!("{server} is {}; its tools show once it connects", state.label())),
        };
        let connected = matches!(self.hub.state(server), Some(ServerState::Connected { .. }));
        let (keys, empty, footer) = if rows.is_empty() && (waiting.is_some() || connected) {
            let status = waiting.unwrap_or_else(|| format!("{server} exposes no tools."));
            (vec![menu_key("esc", "back")], Some(MenuEmpty { status, ..MenuEmpty::default() }), None)
        } else {
            let keys = vec![
                menu_key("a", "allow"),
                menu_key("k", "ask"),
                menu_key("d", "deny"),
                menu_key("esc", "back"),
            ];
            (keys, None, waiting)
        };
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: TOOLS_MENU.into(),
                title: format!("{server} tools"),
                columns: vec!["tool".into(), "setting".into(), "tags".into()],
                rows,
                keys,
                footer,
                selected,
                empty,
                ..Menu::default()
            },
        );
    }

    fn toggle(&self, cx: &CommandCx<'_>, server: &str) {
        let Some(def) = self.hub.def(server) else {
            complain(cx, &format!("{server} was added this session; it can be switched from the next start"));
            return;
        };
        let on = !def.enabled;
        match self.hub.set_enabled(server, on) {
            Ok(()) => {
                let scope = scope_of(def.kind);
                let word = if on { "on" } else { "off" };
                say(cx, &format!("Turned MCP server {server} {word} ({})", confirm::scope_phrase(scope)));
                if scope == Scope::Project {
                    say(cx, confirm::TRUSTED_NOTE);
                }
            }
            Err(e) => complain(cx, &e),
        }
        self.open_servers(cx, Some(server.to_string()));
    }

    fn set_tool(&self, cx: &CommandCx<'_>, server: &str, tool: &str, s: McpSetting) {
        match self.hub.set_tool(server, tool, s) {
            Ok(()) => {
                let scope = self.hub.def(server).map_or(Scope::User, |d| scope_of(d.kind));
                say(cx, &confirm::set(&format!("{server}/{tool}"), setting_name(s), scope));
            }
            Err(e) => complain(cx, &e),
        }
        self.open_tools(cx, server, Some(tool.to_string()));
    }

    // ---- add ----

    /// Step 1, from `/mcp add`: one row whose Enter opens the `command or URL` editor.
    fn ask_target(&self, cx: &CommandCx<'_>) {
        self.changes().pending = None;
        let row = MenuRow {
            prompt: Some(prompt("command or URL", "")),
            ..menu_row("command", vec!["command or URL".into(), "enter types it".into()])
        };
        self.step(cx, ADD_COMMAND, "Add an MCP server: command or URL (step 1 of 3)", vec![row]);
    }

    /// Step 2: the name, prefilled; Enter opens the editor.
    fn ask_name(&self, cx: &CommandCx<'_>, initial: &str) {
        let row = MenuRow {
            prompt: Some(prompt("name", initial)),
            ..menu_row("name", vec!["name".into(), initial.into()])
        };
        self.step(cx, ADD_NAME, "Add an MCP server: name (step 2 of 3)", vec![row]);
    }

    /// Step 3: the file the server goes to.
    fn ask_scope(&self, cx: &CommandCx<'_>) {
        let path = |p: std::path::PathBuf| p.display().to_string();
        let rows = vec![
            menu_row("user", vec!["user".into(), path(self.home.config_toml())]),
            menu_row("project", vec!["project".into(), path(cx.root().join(".teff").join("config.toml"))]),
        ];
        self.step(cx, ADD_SCOPE, "Add an MCP server: scope (step 3 of 3)", rows);
    }

    fn step(&self, cx: &CommandCx<'_>, id: &str, title: &str, rows: Vec<MenuRow>) {
        let first = rows.first().and_then(|r| r.prompt.as_ref()).is_some();
        let keys = vec![menu_key("enter", if first { "type it" } else { "choose" }), menu_key("esc", "cancel")];
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: id.into(),
                title: title.into(),
                columns: vec!["setting".into(), "now".into()],
                rows,
                keys,
                ..Menu::default()
            },
        );
    }

    fn on_target(&self, cx: &CommandCx<'_>, text: &str) {
        let Some(pending) = parse_target(text) else {
            complain(cx, "Type a command or a URL");
            return self.ask_target(cx);
        };
        let name = default_name(&pending);
        self.changes().pending = Some(pending);
        self.ask_name(cx, &name);
    }

    fn on_name(&self, cx: &CommandCx<'_>, typed: &str) {
        let name = typed.trim();
        if !valid_name(name) {
            complain(cx, &format!("{name} is not a valid server name"));
            return self.ask_name(cx, name);
        }
        if self.listed().iter().any(|(n, _, _)| n == name) {
            complain(cx, &format!("There is already a server named {name}"));
            return self.ask_name(cx, name);
        }
        {
            let mut changes = self.changes();
            let Some(pending) = changes.pending.as_mut() else { return };
            pending.name = name.to_string();
        }
        self.ask_scope(cx);
    }

    fn finish_add(&self, cx: &mut CommandCx<'_>, scope: &str) {
        let Some(pending) = self.changes().pending.clone() else { return };
        let project = scope == "project";
        let req = AddRequest {
            name: pending.name.clone(),
            command: pending.command.clone(),
            args: pending.args.clone(),
            url: pending.url.clone(),
            project,
            enable: true,
            ..AddRequest::default()
        };
        match add_server(&self.home, cx.root(), &req) {
            Ok(_) => {
                let (scope, kind) = if project {
                    (Scope::Project, ServerSource::Project)
                } else {
                    (Scope::User, ServerSource::Global)
                };
                {
                    let mut changes = self.changes();
                    changes.pending = None;
                    changes.removed.retain(|n| n != &pending.name);
                    changes.added.retain(|a| a.name != pending.name);
                    changes.added.push(Added { name: pending.name.clone(), kind });
                }
                say(cx, &format!("Added MCP server {} ({})", pending.name, confirm::scope_phrase(scope)));
                if project {
                    say(cx, confirm::TRUSTED_NOTE);
                }
                applied(cx);
            }
            Err(e) => complain(cx, &e),
        }
        close_menu(cx, ADD_SCOPE);
        self.open_servers(cx, Some(pending.name));
    }

    // ---- remove ----

    fn ask_remove(&self, cx: &CommandCx<'_>, name: &str) {
        let Some((_, kind, state)) = self.listed().into_iter().find(|(n, _, _)| n == name) else {
            return complain(cx, &format!("There is no MCP server named {name}"));
        };
        let row = MenuRow {
            prompt: Some(prompt(&format!("remove {name}? (y/n)"), "")),
            ..menu_row(name, vec![name.into(), kind.label().into(), state])
        };
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: REMOVE_MENU.into(),
                title: format!("Remove MCP server {name}"),
                columns: vec!["server".into(), "source".into(), "state".into()],
                rows: vec![row],
                keys: vec![menu_key("enter", "answer"), menu_key("esc", "cancel")],
                ..Menu::default()
            },
        );
    }

    fn on_remove(&self, cx: &mut CommandCx<'_>, name: &str, answer: Option<&str>) {
        close_menu(cx, REMOVE_MENU);
        let yes = answer.is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"));
        let Some((_, kind, _)) = self.listed().into_iter().find(|(n, _, _)| n == name) else {
            return complain(cx, &format!("There is no MCP server named {name}"));
        };
        if !yes {
            say(cx, &format!("Kept MCP server {name}"));
            return self.open_servers(cx, Some(name.to_string()));
        }
        if kind == ServerSource::McpJson {
            complain(cx, &format!("{name} comes from .teff/mcp.json; remove it there"));
            return self.open_servers(cx, Some(name.to_string()));
        }
        match remove_server(&self.home, cx.root(), name, kind == ServerSource::Project) {
            Ok(_) => {
                {
                    let mut changes = self.changes();
                    changes.added.retain(|a| a.name != name);
                    changes.removed.push(name.to_string());
                }
                say(cx, &format!("Removed MCP server {name}"));
                if kind == ServerSource::Project {
                    say(cx, confirm::TRUSTED_NOTE);
                }
                applied(cx);
                self.open_servers(cx, None);
            }
            Err(e) => {
                complain(cx, &e);
                self.open_servers(cx, Some(name.to_string()));
            }
        }
    }
}

impl Command for McpCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.set_server(None);
            let words: Vec<&str> = args.split_whitespace().collect();
            match words.as_slice() {
                [] | ["list"] => self.open_servers(cx, None),
                ["add"] => self.ask_target(cx),
                ["add", rest @ ..] => self.on_target(cx, &rest.join(" ")),
                ["remove" | "rm", name] => self.ask_remove(cx, name),
                _ => complain(cx, &format!("usage: {USAGE}")),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let input = act.input.as_deref();
            match (act.menu.as_str(), act.key.as_str(), act.row.as_deref()) {
                (SERVERS_MENU, "space", Some(server)) => self.toggle(cx, server),
                (SERVERS_MENU, "enter", Some(server)) => {
                    if self.hub.def(server).is_none() {
                        return complain(cx, &format!("{server} was added this session; its tools show from the next start"));
                    }
                    close_menu(cx, SERVERS_MENU);
                    self.open_tools(cx, server, None);
                }
                (SERVERS_MENU, "a", _) => match input {
                    Some(text) => self.on_target(cx, text),
                    None => self.ask_target(cx),
                },
                (ADD_COMMAND, "enter", _) => self.on_target(cx, input.unwrap_or("")),
                (ADD_NAME, "enter", _) => self.on_name(cx, input.unwrap_or("")),
                (ADD_SCOPE, "enter", Some(scope)) => self.finish_add(cx, scope),
                (ADD_COMMAND | ADD_NAME | ADD_SCOPE, "esc", _) => self.changes().pending = None,
                (REMOVE_MENU, "enter", Some(name)) => self.on_remove(cx, name, input),
                (TOOLS_MENU, key @ ("a" | "k" | "d"), Some(tool)) => {
                    let Some(server) = self.server() else { return };
                    let s = match key {
                        "a" => McpSetting::Allow,
                        "k" => McpSetting::Ask,
                        _ => McpSetting::Deny,
                    };
                    self.set_tool(cx, &server, tool, s);
                }
                (TOOLS_MENU, "esc", _) => {
                    let server = self.server();
                    self.set_server(None);
                    self.open_servers(cx, server);
                }
                _ => {}
            }
        })
    }
}
