//! `/cache`: each agent type's prompt-caching values and where each comes from, in
//! `/agent-config`'s layout; `d` makes an agent type inherit again, `c` customizes one key at
//! project or global scope (ADR 0007 section 5).

use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::agent_config::scope_menu;
use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say};
use super::model::DEFAULT_ROLE;
use super::registry::{Command, CommandSpec};
use crate::config::cache::{self, CacheSource, ResolvedCache, ttl_str};
use crate::config::rules;
use crate::config::{self, Role, Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuPrompt, MenuRow};

pub const CACHE_MENU: &str = "cache";
const SCOPE_MENU: &str = "cache.scope";
const KEY_MENU: &str = "cache.key";
const VALUE_MENU: &str = "cache.value";

const AGENTS: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];

/// The keys `c` offers: the label shown, the key in the files, and the fixed values (none for
/// a number).
const KEYS: [(&str, &str, &[&str]); 4] = [
    ("enabled", "enabled", &["true", "false"]),
    ("ttl", "ttl", &["5m", "1h"]),
    ("breakpoints", "breakpoints", &["auto", "tools", "tools+system", "off"]),
    ("min prefix", "min_prefix_tokens", &[]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Inherit,
    Customize,
}

/// A `d` or `c` in progress: the row, then the scope, then (for `c`) the key.
#[derive(Clone, Debug)]
struct Flow {
    row: String,
    action: Action,
    target: Option<Target>,
    key: Option<usize>,
}

pub struct CacheCommand {
    spec: CommandSpec,
    home: TeffHome,
    flow: Mutex<Option<Flow>>,
}

fn role_of(row: &str) -> Option<Role> {
    AGENTS.into_iter().find(|r| r.as_str() == row)
}

/// What a row is called in a sentence: `Worker caching`, `Default caching`.
fn caching_label(row: &str) -> String {
    format!("{} caching", sentence_case(row))
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The settings key a row's `key` (a file key of [`KEYS`]) is written under.
fn setting(row: &str, key: &str) -> String {
    match role_of(row) {
        Some(role) => format!("workflow.cache.{}.{key}", role.as_str()),
        None => format!("cache.{key}"),
    }
}

fn values(r: &ResolvedCache) -> [String; 4] {
    let p = &r.policy;
    [
        if p.enabled { "on" } else { "off" }.to_string(),
        ttl_str(p.ttl).to_string(),
        p.breakpoints.as_str().to_string(),
        p.min_prefix_tokens.map_or_else(|| "provider".to_string(), |n| n.to_string()),
    ]
}

/// The menu rows: each agent type, then `default` (the `config.toml` level); each cell
/// `{value} ({source})`, a row whose values are all built-in dim.
fn rows(layers: &cache::CacheLayers) -> Vec<MenuRow> {
    let resolved = AGENTS
        .iter()
        .map(|r| (r.as_str(), cache::resolve(layers, *r)))
        .chain([(DEFAULT_ROLE, cache::resolve_default(layers))]);
    resolved
        .map(|(name, r)| {
            let mut cells = vec![name.to_string()];
            for (value, source) in values(&r).into_iter().zip(r.sources) {
                cells.push(format!("{value} ({})", source.label()));
            }
            let mut row = menu_row(name, cells);
            row.dim = r.sources.iter().all(|s| *s == CacheSource::BuiltIn);
            row
        })
        .collect()
}

impl CacheCommand {
    pub fn new(home: TeffHome) -> Self {
        CacheCommand {
            spec: CommandSpec::new("cache", "prompt caching per agent type", "/cache"),
            home,
            flow: Mutex::new(None),
        }
    }

    fn set_flow(&self, flow: Option<Flow>) {
        *self.flow.lock().unwrap_or_else(|p| p.into_inner()) = flow;
    }

    fn flow(&self) -> Option<Flow> {
        self.flow.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn layers(&self, cx: &CommandCx<'_>) -> Option<cache::CacheLayers> {
        match cache::layers(&self.home, &cx.project().root) {
            Ok(l) => Some(l),
            Err(e) => {
                complain(cx, &format!("cannot read the settings: {e}"));
                None
            }
        }
    }

    fn open(&self, cx: &CommandCx<'_>, selected: Option<String>) {
        let Some(layers) = self.layers(cx) else { return };
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: CACHE_MENU.into(),
                title: "Prompt caching".into(),
                columns: ["agent", "cache", "ttl", "breakpoints", "min prefix"].map(String::from).to_vec(),
                rows: rows(&layers),
                keys: vec![menu_key("c", "customize"), menu_key("d", "inherit"), menu_key("esc", "close")],
                footer: Some("an agent type without its own value takes default's, then its built-in".into()),
                selected,
                ..Menu::default()
            },
        );
    }

    /// `d` or `c`: the scope picker for `row`.
    fn pick_scope(&self, cx: &CommandCx<'_>, row: &str, action: Action) {
        self.set_flow(Some(Flow {
            row: row.to_string(),
            action,
            target: None,
            key: None,
        }));
        let verb = match action {
            Action::Inherit => "Inherit",
            Action::Customize => "Customize",
        };
        let file = if role_of(row).is_some() { "workflow.json" } else { "config.toml" };
        open_menu(cx, &self.spec.name, scope_menu(SCOPE_MENU, format!("{verb} {row} caching: where"), file));
    }

    /// `d` after the scope: removes the row's keys from that file.
    fn inherit(&self, cx: &mut CommandCx<'_>, flow: &Flow, target: Target) {
        let agent = role_of(&flow.row).map(Role::as_str);
        match cache::clear(&self.home, cx.project(), agent, target) {
            Ok(Some(_)) => {
                say(cx, &confirm::cleared(&caching_label(&flow.row), target.into()));
                applied(cx);
            }
            Ok(None) => {
                let file = if target == Target::Project { "project" } else { "user" };
                say(cx, &format!("{} is not set in the {file} file", sentence_case(&caching_label(&flow.row))));
            }
            Err(e) => complain(cx, &e.to_string()),
        }
    }

    /// `c` after the scope: the key picker with the row's current values.
    fn pick_key(&self, cx: &CommandCx<'_>, flow: &Flow) {
        let Some(layers) = self.layers(cx) else { return };
        let resolved = match role_of(&flow.row) {
            Some(role) => cache::resolve(&layers, role),
            None => cache::resolve_default(&layers),
        };
        let now = values(&resolved);
        let rows = KEYS
            .iter()
            .zip(now)
            .map(|((label, _, _), value)| menu_row(label, vec![(*label).to_string(), value]))
            .collect();
        open_menu(
            cx,
            &self.spec.name,
            Menu {
                menu: KEY_MENU.into(),
                title: format!("Customize {} ({}): key", flow.row, scope_name(flow.target)),
                columns: vec!["key".into(), "now".into()],
                rows,
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "back")],
                footer: None,
                selected: Some("ttl".into()),
                ..Menu::default()
            },
        );
    }

    /// After the key: a picker of its values, or a prompt for a number.
    fn pick_value(&self, cx: &CommandCx<'_>, flow: &Flow, index: usize) {
        let (label, key, options) = KEYS[index];
        let setting = setting(&flow.row, key);
        let title = format!("{} {label} ({})", flow.row, scope_name(flow.target));
        let menu = if options.is_empty() {
            let bound = rules::rule(&setting).and_then(|r| r.kind.label()).unwrap_or_default();
            Menu {
                menu: VALUE_MENU.into(),
                title,
                columns: vec!["value".into()],
                rows: vec![menu_row(key, vec!["type a number of tokens".into()])],
                keys: vec![
                    menu_key_prompt(
                        "enter",
                        "set",
                        MenuPrompt {
                            label: format!("{label} ({bound})"),
                            initial: String::new(),
                            secret: false,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key("esc", "back"),
                ],
                footer: None,
                selected: None,
                ..Menu::default()
            }
        } else {
            Menu {
                menu: VALUE_MENU.into(),
                title,
                columns: vec!["value".into()],
                rows: options.iter().map(|o| menu_row(o, vec![(*o).to_string()])).collect(),
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "back")],
                footer: None,
                selected: None,
                ..Menu::default()
            }
        };
        open_menu(cx, &self.spec.name, menu);
    }

    /// Checks `value` against the key's rule and writes it to the flow's file.
    fn write(&self, cx: &mut CommandCx<'_>, flow: &Flow, index: usize, value: &str) {
        let setting = setting(&flow.row, KEYS[index].1);
        let typed = serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.into()));
        let checked = rules::check(&setting, &typed)
            .or_else(|first| rules::check(&setting, &Value::String(value.into())).map_err(|_| first));
        if let Err(e) = checked {
            return complain(cx, &e);
        }
        let target = flow.target.unwrap_or(Target::Global);
        match config::set(&self.home, cx.project(), &setting, value, target) {
            Ok(_) => {
                let label = format!("{} {}", caching_label(&flow.row), KEYS[index].0);
                say(cx, &confirm::set(&label, value, Scope::from(target)));
                applied(cx);
            }
            Err(e) => complain(cx, &e.to_string()),
        }
    }

    fn back(&self, cx: &CommandCx<'_>, flow: Flow) {
        self.set_flow(None);
        self.open(cx, Some(flow.row));
    }

    fn on_scope(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(mut flow) = self.flow() else { return };
        match (act.key.as_str(), act.row.as_deref()) {
            ("enter", Some(scope @ ("project" | "global"))) => {
                let target = if scope == "project" { Target::Project } else { Target::Global };
                close_menu(cx, SCOPE_MENU);
                match flow.action {
                    Action::Inherit => {
                        self.inherit(cx, &flow, target);
                        self.back(cx, flow);
                    }
                    Action::Customize => {
                        flow.target = Some(target);
                        self.set_flow(Some(flow.clone()));
                        self.pick_key(cx, &flow);
                    }
                }
            }
            ("esc", _) => self.back(cx, flow),
            _ => {}
        }
    }

    fn on_key(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(mut flow) = self.flow() else { return };
        match act.key.as_str() {
            "enter" => {
                let Some(index) = KEYS.iter().position(|(label, _, _)| Some(*label) == act.row.as_deref()) else {
                    return;
                };
                flow.key = Some(index);
                self.set_flow(Some(flow.clone()));
                close_menu(cx, KEY_MENU);
                self.pick_value(cx, &flow, index);
            }
            "esc" => self.back(cx, flow),
            _ => {}
        }
    }

    fn on_value(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(flow) = self.flow() else { return };
        let Some(index) = flow.key else { return };
        match act.key.as_str() {
            "enter" => {
                // A number arrives as the prompt's text; a fixed value as the row chosen.
                let value = match (KEYS[index].2.is_empty(), act.input.as_deref(), act.row.as_deref()) {
                    (true, Some(input), _) => input.trim().to_string(),
                    (false, _, Some(row)) => row.to_string(),
                    _ => return,
                };
                self.write(cx, &flow, index, &value);
                close_menu(cx, VALUE_MENU);
                self.back(cx, flow);
            }
            "esc" => self.back(cx, flow),
            _ => {}
        }
    }
}

fn scope_name(target: Option<Target>) -> &'static str {
    match target {
        Some(Target::Project) => "project",
        _ => "global",
    }
}

impl Command for CacheCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.set_flow(None);
            self.open(cx, None);
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match act.menu.as_str() {
                SCOPE_MENU => self.on_scope(act, cx),
                KEY_MENU => self.on_key(act, cx),
                VALUE_MENU => self.on_value(act, cx),
                CACHE_MENU => {
                    let Some(row) = act.row.clone() else { return };
                    match act.key.as_str() {
                        "c" => self.pick_scope(cx, &row, Action::Customize),
                        "d" => self.pick_scope(cx, &row, Action::Inherit),
                        _ => {}
                    }
                }
                _ => {}
            }
        })
    }
}
