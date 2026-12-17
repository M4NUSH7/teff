//! `/cache`: each agent type's prompt-caching values and where each comes from, in
//! `/agent-config`'s layout; `c` sets one key at project or global scope and `d` clears the
//! scope's `[cache]` table, for every agent type (ADR 0007 section 5).

use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::agent_config::scope_menu;
use super::confirm::{self, Scope};
use super::menu::{applied, close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say};
use super::settings_first;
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

/// The one setting's name in a sentence; it holds for every agent type.
fn caching_label() -> String {
    format!("{} caching", sentence_case(DEFAULT_ROLE))
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The settings key a file key of [`KEYS`] is written under.
fn setting(key: &str) -> String {
    format!("cache.{key}")
}

/// The four values in words: on or off, the lifetime, the breakpoints, the smallest prefix.
fn values(r: &ResolvedCache) -> [String; 4] {
    let p = &r.policy;
    [
        if p.enabled { "on" } else { "off" }.to_string(),
        settings_first::value_text("cache.ttl", &Value::String(ttl_str(p.ttl))),
        p.breakpoints.as_str().to_string(),
        p.min_prefix_tokens.map_or_else(|| "the provider's own".to_string(), |n| n.to_string()),
    ]
}

/// Where the values come from, in a sentence.
fn from_words(sources: &[CacheSource; 4]) -> String {
    let set = |wanted: CacheSource| sources.contains(&wanted);
    match (set(CacheSource::Project), set(CacheSource::Global)) {
        (true, true) => "set in the project file and the user file".to_string(),
        (true, false) => "set in the project file".to_string(),
        (false, true) => "set in the user file".to_string(),
        (false, false) => "built in".to_string(),
    }
}

/// The menu rows: each agent type, then `default` (the `config.toml` level), each with its
/// lifetime in words (`off` when caching is off); a row whose values are all built-in is dim.
fn rows(layers: &cache::CacheLayers) -> Vec<MenuRow> {
    let resolved = AGENTS
        .iter()
        .map(|r| (r.as_str(), cache::resolve(layers, *r)))
        .chain([(DEFAULT_ROLE, cache::resolve_default(layers))]);
    resolved
        .map(|(name, r)| {
            let [enabled, ttl, breakpoints, prefix] = values(&r);
            let value = if r.policy.enabled { ttl } else { enabled };
            let mut row = menu_row(name, vec![sentence_case(name), value]);
            row.hint = Some(format!("marks at {breakpoints}, smallest prefix {prefix}"));
            row.help = Some(from_words(&r.sources));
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
                columns: Vec::new(),
                rows: rows(&layers),
                keys: vec![menu_key("c", "customize"), menu_key("d", "back to default"), menu_key("esc", "close")],
                footer: Some("One setting for every agent type; a value not set takes the type's built-in".into()),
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
            Action::Inherit => "Back to default for",
            Action::Customize => "Customize",
        };
        open_menu(cx, &self.spec.name, scope_menu(SCOPE_MENU, format!("{verb} {DEFAULT_ROLE} caching: where"), "config.toml"));
    }

    /// `d` after the scope: removes the caching table from that file.
    fn inherit(&self, cx: &mut CommandCx<'_>, target: Target) {
        match cache::clear(&self.home, cx.project(), target) {
            Ok(Some(_)) => {
                say(cx, &confirm::cleared(&caching_label(), target.into()));
                applied(cx);
            }
            Ok(None) => {
                let file = if target == Target::Project { "project" } else { "user" };
                say(cx, &format!("{} is not set in the {file} file", sentence_case(&caching_label())));
            }
            Err(e) => complain(cx, &e.to_string()),
        }
    }

    /// `c` after the scope: the key picker with the current values.
    fn pick_key(&self, cx: &CommandCx<'_>, flow: &Flow) {
        let Some(layers) = self.layers(cx) else { return };
        let now = values(&cache::resolve_default(&layers));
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
                title: format!("Customize {DEFAULT_ROLE} ({}): key", scope_name(flow.target)),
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
        let setting = setting(key);
        let title = format!("{DEFAULT_ROLE} {label} ({})", scope_name(flow.target));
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
        let setting = setting(KEYS[index].1);
        let typed = serde_json::from_str::<Value>(value).unwrap_or_else(|_| Value::String(value.into()));
        let checked = rules::check(&setting, &typed)
            .or_else(|first| rules::check(&setting, &Value::String(value.into())).map_err(|_| first));
        if let Err(e) = checked {
            return complain(cx, &e);
        }
        let target = flow.target.unwrap_or(Target::Global);
        match config::set(&self.home, cx.project(), &setting, value, target) {
            Ok(_) => {
                let label = format!("{} {}", caching_label(), KEYS[index].0);
                let shown = settings_first::value_text(&setting, &typed);
                say(cx, &confirm::saved(&label, &shown, Scope::from(target), false));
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
                        self.inherit(cx, target);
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
