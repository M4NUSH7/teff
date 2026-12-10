//! `/agents`: running, queued and finished subagents, then the role definitions.

use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_store::now_ms;

use super::display::{display_id, initial_of, peer_sessions, resolve};
use super::{AgentRow, Manager, RolePromptsSlot, builtin_prompt, label_of};
use crate::agents::{self, EffectiveAgent, Network};
use crate::config::{self, Settings, Sources, TeffHome};
use crate::commands::{Command, CommandSpec, close_menu, complain, menu_key, menu_row, open_menu, say, say_lines};
use crate::engine::CommandCx;
use crate::protocol::{AgentId, Event, Menu, MenuAct, MenuRow, Role, SessionId};

const MENU: &str = "agents";
const ROLES: [&str; 5] = ["orchestrator", "worker", "implementor", "reviewer", "utility"];

pub struct AgentsCommand {
    spec: CommandSpec,
    manager: Arc<Manager>,
    home: PathBuf,
    project: PathBuf,
}

impl AgentsCommand {
    pub fn new(manager: Arc<Manager>, home: PathBuf, project: PathBuf) -> Self {
        AgentsCommand {
            spec: CommandSpec::new("agents", "running and queued subagents; role definitions", "/agents [id]"),
            manager,
            home,
            project,
        }
    }

    /// The prompt of a role and where it comes from: a definition file, the prompt slot, or built in.
    fn definition(&self, cx: &CommandCx<'_>, name: &str) -> (String, String) {
        let role = role_of(name);
        let file = [self.project.join(".teff").join("agents"), self.home.join("agents")]
            .into_iter()
            .map(|dir| dir.join(format!("{name}.md")))
            .find(|p| p.is_file());
        let from_file = file.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| body(&t));
        let from_slot = cx.get::<RolePromptsSlot>().and_then(|s| s.0.prompt(role));
        let source = match (&file, &from_slot) {
            (_, Some(_)) => "role prompts".into(),
            (Some(path), None) => path.display().to_string(),
            (None, None) => "built-in".into(),
        };
        let prompt = from_slot.or(from_file).unwrap_or_else(|| builtin_prompt(role, false).to_string());
        (source, prompt)
    }

    /// Where the settings put an agent's table: the layer, file and line, or built in.
    fn origin(sources: Option<&Sources>, name: &str) -> String {
        let at = |key: String| sources.and_then(|s| s.origin(&key));
        at(format!("workflow.agents.{name}.base"))
            .or_else(|| at(format!("workflow.agents.{name}")))
            .map_or_else(|| "built-in".to_string(), config::layers::Origin::describe)
    }

    fn sources(&self, cx: &CommandCx<'_>) -> Option<Sources> {
        config::load_with_sources(&TeffHome::at(&self.home), cx.project(), cx.library(), &self.project).ok().map(|(_, s)| s)
    }

    /// The table-defined agents beyond the five fixed rows, each with its origin.
    fn defined_rows(&self, settings: &Settings, sources: Option<&Sources>) -> Vec<MenuRow> {
        agents::defined(settings)
            .into_iter()
            .filter(|name| !ROLES.contains(&name.as_str()))
            .map(|name| {
                let (base, model, origin) = match agents::resolve(&name, settings) {
                    Ok(e) => (e.base.name().to_string(), e.models.first().map_or_else(|| "-".into(), ToString::to_string), Self::origin(sources, &name)),
                    Err(e) => ("invalid".into(), "-".into(), e.to_string()),
                };
                let mut row = menu_row(&format!("role:{name}"), vec![name, base, "-".into(), origin, model, "-".into()]);
                row.dim = true;
                row
            })
            .collect()
    }

    fn open(&self, cx: &CommandCx<'_>, selected: Option<String>) {
        let tree = self.manager.tree_sessions();
        let peers = peer_sessions(&tree, [cx.session()]);
        let mut rows: Vec<MenuRow> = self.manager.snapshot().iter().map(|r| agent_row(r, &peers)).collect();
        for name in ROLES {
            let (source, _) = self.definition(cx, name);
            let shown = if name == "orchestrator" {
                format!("{name} {}", display_id('O', cx.session(), &peers))
            } else {
                name.to_owned()
            };
            let mut row = menu_row(
                &format!("role:{name}"),
                vec![shown, "role".into(), "-".into(), source, "-".into(), "-".into()],
            );
            row.dim = true;
            rows.push(row);
        }
        let settings = self.manager.shared().map(|s| s.settings.clone());
        if let Some(settings) = &settings {
            rows.extend(self.defined_rows(settings, self.sources(cx).as_ref()));
        }
        let notes = settings.as_deref().map(agents::check).unwrap_or_default();
        let footer = "k stops the selected running agent; enter talks to it or prints a role's prompt; i prints its resolved entry";
        open_menu(
            cx,
            MENU,
            Menu {
                menu: MENU.into(),
                title: "agents".into(),
                columns: ["agent", "role", "task", "state", "model", "elapsed"].map(String::from).to_vec(),
                rows,
                keys: vec![menu_key("k", "interrupt"), menu_key("enter", "talk"), menu_key("i", "entry"), menu_key("esc", "close")],
                footer: Some(if notes.is_empty() { footer.to_string() } else { format!("{footer}; {}", notes.join("; ")) }),
                selected,
                ..Menu::default()
            },
        );
    }
}

/// An entry as lines: what it is, what it may use and its caps.
fn entry_lines(e: &EffectiveAgent) -> Vec<String> {
    let list = |items: &[String]| if items.is_empty() { "-".to_string() } else { items.join(", ") };
    let models: Vec<String> = e.models.iter().map(ToString::to_string).collect();
    let network = match &e.access.network {
        Network::Off => "off".to_string(),
        Network::Ask => "ask".to_string(),
        Network::Hosts(hosts) => list(hosts),
    };
    let cap = |v: Option<String>| v.unwrap_or_else(|| "-".into());
    let mut lines = vec![
        format!("base {} | effort {} | prefix {}", e.base.name(), e.effort, e.id_prefix),
        format!("models {}", list(&models)),
        format!("tools {}", list(&e.access.tools)),
        format!("read {} | write {}", list(&e.access.read), list(&e.access.write)),
        format!("exec {} | network {network} | mcp {}", list(&e.access.exec), list(&e.access.mcp)),
        format!(
            "max_turns {} | budget_usd {} | budget_tokens {}",
            e.max_turns,
            cap(e.budget_usd.map(|v| v.to_string())),
            cap(e.budget_tokens.map(|v| v.to_string()))
        ),
        format!("skills {} | may_spawn {}", list(&e.skills), list(&e.may_spawn)),
    ];
    if !e.description.is_empty() {
        lines.insert(0, e.description.clone());
    }
    if let Some(prompt) = &e.prompt {
        lines.push(format!("prompt {prompt}"));
    }
    lines
}

fn role_of(name: &str) -> Role {
    match name {
        "worker" => Role::Worker,
        "implementor" => Role::Implementor,
        "reviewer" => Role::Reviewer,
        "utility" => Role::Utility,
        _ => Role::Orchestrator,
    }
}

/// A definition file without its frontmatter.
fn body(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    match text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---")) {
        Some((_, after)) => after.trim_start_matches(['\n', '-']).trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// `explore-1 E-A12F`: the internal label, then the display id.
fn agent_row(r: &AgentRow, peers: &[SessionId]) -> MenuRow {
    let end = r.ended_ms.unwrap_or_else(now_ms);
    let elapsed = r.started_ms.map_or_else(|| "-".into(), |s| format_elapsed((end - s).max(0) / 1000));
    let mut row = menu_row(
        &format!("agent:{}", r.agent.0),
        vec![
            format!("{} {}", r.agent.0, display_id(initial_of(label_of(&r.agent)), &r.session, peers)),
            label_of(&r.agent).into(),
            r.task.as_ref().map_or_else(|| "-".into(), |t| t.0.clone()),
            r.state.label().into(),
            r.model.clone().unwrap_or_else(|| "-".into()),
            elapsed,
        ],
    );
    row.dim = !r.state.active();
    row
}

fn format_elapsed(secs: i64) -> String {
    if secs >= 60 { format!("{}m{:02}s", secs / 60, secs % 60) } else { format!("{secs}s") }
}

impl Command for AgentsCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let arg = args.trim();
            if arg.is_empty() {
                self.open(cx, None);
                return;
            }
            match resolve(arg, &self.manager.known()) {
                Ok(found) => {
                    let _ = cx.events().try_send(Event::FocusAgent { agent: found.agent });
                }
                Err(e) => complain(cx, &e.to_string()),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(row) = act.row.as_deref() else { return };
            match (act.key.as_str(), row.split_once(':')) {
                ("k", Some(("agent", id))) => {
                    let agent = AgentId(id.to_string());
                    if self.manager.interrupt(&agent) {
                        say(cx, &format!("interrupted {id}"));
                    } else {
                        complain(cx, &format!("{id} is not queued or running"));
                    }
                    self.open(cx, Some(row.to_string()));
                }
                ("enter", Some(("agent", id))) => {
                    let _ = cx.events().try_send(Event::FocusAgent { agent: AgentId(id.to_string()) });
                    close_menu(cx, MENU);
                }
                ("enter", Some(("role", name))) => {
                    let settings = self.manager.shared().map(|s| s.settings.clone());
                    let entry = settings.as_deref().and_then(|s| agents::resolve(name, s).ok());
                    let mut lines = if ROLES.contains(&name) {
                        let (source, prompt) = self.definition(cx, name);
                        let mut lines = vec![format!("{name} ({source})")];
                        lines.extend(prompt.lines().map(String::from));
                        lines
                    } else {
                        let origin = Self::origin(self.sources(cx).as_ref(), name);
                        vec![format!("{name} ({origin})")]
                    };
                    match entry {
                        Some(entry) => lines.extend(entry_lines(&entry)),
                        None if !ROLES.contains(&name) => lines.push(format!("{name} does not resolve; see the notes under the table")),
                        None => {}
                    }
                    say_lines(cx, &lines).await;
                }
                ("i", Some(("agent", id))) => {
                    let lines = match self.manager.resolved_of(&AgentId(id.to_string())) {
                        Some(entry) => entry_lines(&entry),
                        None => vec![format!("no entry recorded for {id}")],
                    };
                    say_lines(cx, &lines).await;
                }
                _ => {}
            }
        })
    }
}
