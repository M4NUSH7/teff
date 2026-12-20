//! The seventeen listed commands: the rows, the old forms, the options, the text screens and their tabs.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::path::Path;
use std::process::Command as Process;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry, say};
use teff_core::config::Settings;
use teff_core::engine::{CommandCx, Commands};
use teff_core::learned::{LearnedStore, entry_id};
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{
    CommandInfo, CommandKind, Control, ControlKind, Event, FrontEnd, Menu, MenuRow, MenuTab, Op, PermissionMode, Role,
    StatsView,
};
use teff_core::session::{Approvals, SessionHandle, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ProviderError, Usage};

/// A command that says its own name and arguments.
struct Stub {
    spec: CommandSpec,
}

impl Stub {
    fn arc(name: &str) -> Arc<Stub> {
        Arc::new(Stub { spec: CommandSpec::new(name, "a stub", &format!("/{name}")) })
    }
}

impl Command for Stub {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { say(cx, &format!("stub {} [{args}]", self.spec.name)) })
    }
}

/// The commands only the `teff` binary registers.
const BIN: [&str; 4] = ["provider", "doctor", "wipe-credentials", "providers-decisions"];

fn session_with(env: &Env, names: &[&str], script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    let names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
    engine_with(&env.root, script, Approvals::Interactive, move |b| {
        let registry = b.get::<Registry>().expect("the registry is installed");
        for name in &names {
            registry.register(Stub::arc(name));
        }
    })
}

async fn list(front: &mut FrontEnd) -> Vec<CommandInfo> {
    let (_, events) = start(front).await;
    match events.into_iter().last() {
        Some(Event::CommandList { commands }) => commands,
        other => panic!("no command list: {other:?}"),
    }
}

fn registry_of(names: &[&str]) -> Registry {
    let registry = Registry::new();
    for name in names {
        registry.register(Stub::arc(name));
    }
    registry
}

fn pair(name: &str, args: &str) -> (String, String) {
    (name.to_string(), args.to_string())
}

const PRIMARIES: [&str; 17] = [
    "new", "resume", "rename", "model", "settings", "compact", "providers", "agents", "context", "permissions", "memory",
    "skills", "mcp", "workflow", "handoff", "help", "quit",
];

const SUMMARIES: [&str; 17] = [
    "Start a fresh session",
    "Open an earlier session",
    "Give this session a name",
    "Choose the models",
    "Change how teff works",
    "Shrink the context now",
    "Connect model providers",
    "Running agents and replies",
    "What fills the context, and the cost",
    "What teff may do without asking",
    "What teff remembers here",
    "Show and hide skills",
    "MCP servers and their tools",
    "Waves, gate, git and branches",
    "Write notes for the next session",
    "Keys, commands and a health check",
    "End teff",
];

/// The children each of the 17 lists, in order.
const CHILDREN: [(&str, &[&str]); 17] = [
    ("new", &[]),
    ("resume", &[]),
    ("rename", &[]),
    ("model", &[]),
    ("settings", &[]),
    ("compact", &[]),
    ("providers", &["add", "check", "remove"]),
    ("agents", &["reply", "batch", "direct"]),
    ("context", &[]),
    ("permissions", &[]),
    ("memory", &["compile", "keywords"]),
    ("skills", &[]),
    ("mcp", &["add"]),
    ("workflow", &["waves", "gate", "git", "branches"]),
    ("handoff", &[]),
    ("help", &["keys", "commands", "health"]),
    ("quit", &[]),
];

/// Every old form of v0.3.0 and what it ran as: name, arguments, command, its arguments.
const FORMS: &[(&str, &str, &str, &str)] = &[
    // a command alone
    ("model", "", "model", ""),
    ("settings", "", "config", ""),
    ("session", "", "session", ""),
    ("context", "", "context", ""),
    ("agents", "", "agents", ""),
    ("memory", "", "memory", ""),
    ("skills", "", "skills", ""),
    ("mcp", "", "mcp", ""),
    ("providers", "", "provider", ""),
    ("permissions", "", "permissions", ""),
    ("help", "", "help", ""),
    // the aliases and the old config and login names
    ("config", "", "config", ""),
    ("login", "", "provider", ""),
    ("provider", "", "provider", ""),
    ("login", "add acme", "provider", "add acme"),
    ("config", "models", "config", "models"),
    // every child of v0.3.0
    ("model", "main", "model", "main"),
    ("model", "orchestrator", "model", "orchestrator"),
    ("model", "implementor", "model", "implementor"),
    ("model", "worker", "model", "worker"),
    ("model", "reviewer", "model", "reviewer"),
    ("model", "utility", "model", "utility"),
    ("model", "decision", "model", "decision"),
    ("settings", "models", "config", "models"),
    ("settings", "harness", "config", "harness"),
    ("settings", "output", "config", "output"),
    ("settings", "workflow", "config", "workflow"),
    ("settings", "cache", "config", "cache"),
    ("settings", "hooks", "config", "hooks"),
    ("session", "new", "new", ""),
    ("session", "resume", "resume", ""),
    ("session", "compact", "compact", ""),
    ("session", "handoff", "handoff", ""),
    ("session", "quit", "quit", ""),
    ("context", "usage", "context", ""),
    ("context", "budget", "budget", ""),
    ("context", "stats", "stats", ""),
    ("agents", "list", "agents", ""),
    ("agents", "orchestrator", "orchestrator", ""),
    ("agents", "stop", "orchestrator-kill", ""),
    ("agents", "reply", "reply", ""),
    ("agents", "batch", "batch", ""),
    ("agents", "direct", "direct", ""),
    ("workflow", "waves", "waves", ""),
    ("workflow", "gate", "gate", ""),
    ("workflow", "git", "git", ""),
    ("workflow", "branches", "branches", ""),
    ("memory", "show", "memory", ""),
    ("memory", "compile", "compile-memory", ""),
    ("memory", "sot", "sot", ""),
    ("skills", "browse", "skills", "browse"),
    ("skills", "hide", "skills", "hide"),
    ("skills", "show", "skills", "show"),
    ("mcp", "list", "mcp", ""),
    ("permissions", "mode", "mode", ""),
    ("permissions", "rules", "permissions", ""),
    ("help", "keys", "help", "keys"),
    // children with an argument after them
    ("workflow", "neverprune true X", "neverprune-true", "X"),
    ("mcp", "add X", "mcp", "add X"),
    ("mcp", "remove X", "mcp", "remove X"),
    ("providers", "add X", "provider", "add X"),
    ("providers", "check X", "provider", "check X"),
    ("providers", "remove X", "provider", "remove X"),
    ("providers", "decisions X", "providers-decisions", "X"),
    ("providers", "wipe-credentials X", "wipe-credentials", "X"),
    ("help", "doctor X", "doctor", "X"),
    // the dash and the colon spellings
    ("session-new", "", "new", ""),
    ("session:new", "", "new", ""),
    ("session-resume", "abc", "resume", "abc"),
    ("session:resume", "abc", "resume", "abc"),
    ("agents-direct", "x y", "direct", "x y"),
    ("agents:direct", "x y", "direct", "x y"),
    ("agents-stop", "2", "orchestrator-kill", "2"),
    ("agents:stop", "2", "orchestrator-kill", "2"),
    ("context-budget", "", "budget", ""),
    ("context:budget", "", "budget", ""),
    ("settings-output", "", "config", "output"),
    ("settings:output", "", "config", "output"),
    ("model-worker", "", "model", "worker"),
    ("model:worker", "", "model", "worker"),
    ("providers-decisions", "", "providers-decisions", ""),
    ("providers:decisions", "", "providers-decisions", ""),
    ("help-keys", "", "help", "keys"),
    ("help:keys", "", "help", "keys"),
    ("memory-compile", "", "compile-memory", ""),
    ("memory:compile", "", "compile-memory", ""),
    // names that are no command and no split
    ("clear", "", "clear", ""),
    ("agent-config-worker", "", "agent-config-worker", ""),
    ("output-style-efficient", "", "output-style-efficient", ""),
    ("workflow-global", "", "workflow-global", ""),
];

fn words(run: &str) -> String {
    run.trim().trim_start_matches('/').to_lowercase()
}

async fn screens(front: &mut FrontEnd, on: bool) {
    front.ops.send(Op::Screens { on }).await.unwrap();
}

/// The last menu of `events` with this id, as one value.
fn menu_at(events: &[Event], id: &str) -> Option<Menu> {
    events.iter().rev().find_map(|e| match e {
        Event::Menu { menu, title, columns, rows, keys, footer, selected, search, empty, tabs, tab } if menu == id => {
            Some(Menu {
                menu: menu.clone(),
                title: title.clone(),
                columns: columns.clone(),
                rows: rows.clone(),
                keys: keys.clone(),
                footer: footer.clone(),
                selected: selected.clone(),
                search: search.clone(),
                empty: empty.clone(),
                tabs: tabs.clone(),
                tab: *tab,
            })
        }
        _ => None,
    })
}

fn menu_ids(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Menu { menu, .. } => Some(menu.clone()),
            _ => None,
        })
        .collect()
}

fn has_text(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::Text { .. }))
}

fn stats_views(events: &[Event]) -> Vec<StatsView> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatsView { view } => Some(view.clone()),
            _ => None,
        })
        .collect()
}

fn labels(tabs: &[MenuTab]) -> Vec<&str> {
    tabs.iter().map(|t| t.label.as_str()).collect()
}

fn stop_index(control: &Control, value: &str) -> usize {
    control
        .stops
        .iter()
        .position(|s| s.value == value)
        .unwrap_or_else(|| panic!("no stop {value} in {:?}", control.stops))
}

fn row_with<'a>(rows: &'a [MenuRow], text: &str) -> Option<&'a MenuRow> {
    rows.iter().find(|r| r.key == text || r.cells.iter().any(|c| c.contains(text)))
}

#[tokio::test]
async fn sixteen_commands_in_order() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    let listed: Vec<&CommandInfo> = rows.iter().filter(|r| r.kind == CommandKind::Command && !r.hidden).collect();
    let names: Vec<&str> = listed.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, PRIMARIES, "a bare / lists the seventeen commands and nothing else");
    let summaries: Vec<&str> = listed.iter().map(|r| r.summary.as_str()).collect();
    assert_eq!(summaries, SUMMARIES);
    finish(front, handle).await;
}

#[tokio::test]
async fn only_listed_children_are_rows() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    let children: Vec<&CommandInfo> = rows.iter().filter(|r| r.kind == CommandKind::Child && !r.hidden).collect();
    for (primary, expected) in CHILDREN {
        let got: Vec<&str> =
            children.iter().filter(|r| r.parent.as_deref() == Some(primary)).map(|r| r.name.as_str()).collect();
        assert_eq!(got, expected, "/{primary}: one row per listed child, in order, and no other");
    }
    let total: usize = CHILDREN.iter().map(|(_, c)| c.len()).sum();
    assert_eq!(children.len(), total, "no child row belongs to a command outside the seventeen: {children:?}");
    finish(front, handle).await;
}

#[test]
fn every_old_form_still_runs() {
    assert_eq!(FORMS.len(), 90, "the table holds the 90 old forms");
    let registry = registry_of(&["config", "provider", "neverprune-true", "neverprune-false"]);
    for (name, args, runs, with) in FORMS {
        assert_eq!(registry.route(name, args), pair(runs, with), "/{name} {args}");
    }
    // The one change: a bare /workflow opens the waves.
    assert_eq!(registry.route("workflow", ""), pair("waves", ""));
}

#[tokio::test]
async fn old_names_point_at_their_command() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    assert!(rows.iter().any(|r| r.name == "new" && !r.hidden), "/new is a listed command");
    let belongs_to = |name: &str| {
        rows.iter().find(|r| r.hidden && r.name == name).map(|r| r.canonical.clone().unwrap_or_default())
    };
    let first = |text: String| text.split(' ').next().unwrap_or_default().to_string();
    // Names every session registers.
    for (name, target) in [
        ("stats", "context"),
        ("budget", "context"),
        ("mode", "permissions"),
        ("provider", "providers"),
        ("doctor", "help"),
        ("config", "settings"),
    ] {
        let found = belongs_to(name).unwrap_or_else(|| panic!("no hidden row /{name}"));
        assert_eq!(first(found), target, "/{name}");
    }
    // Names that exist when the command behind them is registered.
    for (name, target) in [
        ("login", "providers"),
        ("sot", "memory"),
        ("compile-memory", "memory"),
    ] {
        if let Some(found) = belongs_to(name) {
            assert_eq!(first(found), target, "/{name}");
        }
    }
    // The old settings page names are no longer pointers to another command.
    for old in ["harness", "cache", "hooks", "output-style"] {
        if let Some(row) = rows.iter().find(|r| r.hidden && r.name == old) {
            assert_eq!(row.canonical, None, "/{old} is no old name of another command");
        }
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn session_still_works_in_three_spellings() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    let session = rows.iter().find(|r| r.name == "session").expect("/session is a row");
    assert!(session.hidden, "/session still runs but is no longer listed");
    for (name, args) in [("session", "new"), ("session-new", ""), ("session:new", "")] {
        let events = command(&mut front, name, args).await;
        assert!(events.iter().any(|e| matches!(e, Event::SessionStarted { .. })), "/{name} {args}: {events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
    }
    let events = command(&mut front, "session", "").await;
    let menu = menu_at(&events, "session").expect("a bare /session opens its menu");
    let ids: Vec<&str> = menu.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(ids, ["new", "resume", "compact", "handoff", "quit"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn options_come_with_notes() {
    let env = Env::new();
    // An earlier session of the same project, so there is something to resume.
    let (mut first, handle) = session(&env, ScriptedProvider::new(vec![text_reply("hello")]));
    let (earlier, _) = start(&mut first).await;
    turn(&mut first, "hi").await;
    finish(first, handle).await;

    let (mut front, handle, _models) = override_session(&env);
    let rows = list(&mut front).await;
    let row = |name: &str| rows.iter().find(|r| r.name == name && !r.hidden).unwrap_or_else(|| panic!("no row /{name}"));
    let notes_match = |r: &CommandInfo| assert_eq!(r.arg_notes.len(), r.args.len(), "/{}: a note for each option", r.name);

    let model = row("model");
    notes_match(model);
    let at = model.args.iter().position(|a| a.contains("scripted-1")).expect("the connected model is offered");
    assert!(!model.arg_notes[at].is_empty(), "the model comes with its provider: {model:?}");
    assert!(!model.args.iter().any(|a| a.contains("free-model")), "a model without a key is not offered: {model:?}");

    let resume = row("resume");
    notes_match(resume);
    assert!(resume.args.iter().any(|a| a.contains(&earlier.0)), "the earlier session is offered: {resume:?}");
    assert!(resume.arg_notes.iter().all(|n| !n.is_empty()), "each session comes with its age: {resume:?}");

    let settings = row("settings");
    notes_match(settings);
    let groups: Vec<String> = settings.args.iter().map(|a| a.to_lowercase()).collect();
    assert_eq!(groups, ["essentials", "models", "work", "git", "context", "screen", "changed"]);
    finish(front, handle).await;
}

/// The models of `OverrideModels` where the provider `other` has a key once `connected` is set.
struct Flip {
    inner: OverrideModels,
    connected: Arc<AtomicBool>,
}

impl Models for Flip {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        self.inner.set_override(role, key)
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        self.inner.current(role)
    }

    fn reload(&self, settings: Arc<Settings>) {
        self.inner.reload(settings);
    }

    fn set_effort(&self, role: Role, effort: Option<Effort>) -> Result<(), String> {
        self.inner.set_effort(role, effort)
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        self.inner.effort(role)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        let mut all = self.inner.choices();
        for choice in &mut all {
            if choice.key.provider == "other" {
                choice.has_key = self.connected.load(Ordering::SeqCst);
            }
        }
        all
    }
}

fn has_list(events: &[Event]) -> bool {
    events.iter().any(|e| matches!(e, Event::CommandList { .. }))
}

#[tokio::test]
async fn list_is_sent_again_only_when_it_changed() {
    let env = Env::new();
    let connected = Arc::new(AtomicBool::new(false));
    let models = Arc::new(Flip {
        inner: OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))),
        connected: connected.clone(),
    });
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    start(&mut front).await;

    let help = command(&mut front, "help", "").await;
    let permissions = command(&mut front, "permissions", "").await;
    assert!(!has_list(&help) && !has_list(&permissions), "two commands with no effect send no list: {help:?} {permissions:?}");

    connected.store(true, Ordering::SeqCst);
    let after = command(&mut front, "help", "").await;
    let list = after.iter().find_map(|e| match e {
        Event::CommandList { commands } => Some(commands),
        _ => None,
    });
    let list = list.expect("a connected provider sends the list again");
    let model = list.iter().find(|r| r.name == "model" && !r.hidden).expect("the model row");
    assert!(model.args.iter().any(|a| a.contains("free-model")), "the new provider's model is offered: {model:?}");

    let again = command(&mut front, "help", "").await;
    assert!(!has_list(&again), "the same rows are not sent twice");
    finish(front, handle).await;
}

#[tokio::test]
async fn text_becomes_a_screen() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let inline = command(&mut front, "git", "").await;
    let lines = findings(&inline);
    assert_eq!(lines, ["not a git repository; git policy inactive"], "{inline:?}");

    screens(&mut front, true).await;
    let events = command(&mut front, "git", "").await;
    let menu = menu_at(&events, "screen-git").expect("/git opens a screen");
    assert_eq!(menu_ids(&events), ["screen-git"], "one menu: {events:?}");
    for line in &lines {
        assert!(menu.rows.iter().any(|r| r.cells.iter().any(|c| c.trim() == line)), "{line}: {:?}", menu.rows);
    }
    assert!(!has_text(&events), "no text event is sent: {events:?}");
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn sections_become_groups() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let events = command(&mut front, "permissions", "").await;
    let menu = menu_at(&events, "screen-permissions").expect("/permissions opens a screen");
    let mut groups: Vec<&str> = Vec::new();
    for group in menu.rows.iter().filter_map(|r| r.group.as_deref()) {
        if groups.last() != Some(&group) {
            groups.push(group);
        }
    }
    assert_eq!(groups, ["rules", "learned approvals"], "{:?}", menu.rows);
    for row in &menu.rows {
        for cell in &row.cells {
            let cell = cell.trim_start();
            assert!(!cell.starts_with("change with"), "the line `change with ...` is left out: {cell}");
            assert!(!cell.starts_with("mode  "), "the line `mode ...` is left out: {cell}");
        }
    }
    let mode = menu.rows.first().and_then(|r| r.control.as_ref()).expect("the first row is the mode control");
    let stops: Vec<&str> = mode.stops.iter().map(|s| s.value.as_str()).collect();
    assert_eq!(stops, ["manual", "auto", "yolo"]);
    assert_eq!(mode.kind, ControlKind::Slider);
    assert!(!has_text(&events), "{events:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn inline_output_is_unchanged() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let on = command(&mut front, "git", "").await;
    assert!(menu_at(&on, "screen-git").is_some(), "with screens on, /git is a screen");

    screens(&mut front, false).await;
    let git = command(&mut front, "git", "").await;
    assert_eq!(findings(&git), ["not a git repository; git policy inactive"], "{git:?}");
    assert!(menu_ids(&git).is_empty(), "{git:?}");
    let branches = command(&mut front, "branches", "").await;
    assert_eq!(findings(&branches), ["not a git repository"], "{branches:?}");
    assert!(menu_ids(&branches).is_empty(), "{branches:?}");
    let permissions = command(&mut front, "permissions", "").await;
    assert_eq!(sections(&permissions), ["rules", "learned approvals"], "{permissions:?}");
    let lines = said_lines(&permissions);
    assert!(lines.contains(&"no learned approvals".to_string()), "{lines:?}");
    assert!(lines.contains(&"change with: teff config permissions.<key> <value>".to_string()), "{lines:?}");
    assert!(menu_ids(&permissions).is_empty(), "{permissions:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn action_arguments_print() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let bare = command(&mut front, "permissions", "").await;
    assert!(menu_at(&bare, "screen-permissions").is_some(), "a bare /permissions is a screen");
    let remove = command(&mut front, "permissions", "remove deadbeef").await;
    assert_eq!(findings(&remove), ["no entry deadbeef"], "{remove:?}");
    assert!(menu_ids(&remove).is_empty(), "an action argument opens no screen: {remove:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn tabs_by_menu() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let workflow = ["Waves", "Gate", "Git", "Branches"];
    let memory = ["Memories", "Keywords"];
    let help = ["Keys", "Commands", "Health"];
    let cases: [(&str, &str, &str, &[&str], &str); 8] = [
        ("waves", "", "screen-waves", &workflow, "Waves"),
        ("git", "", "screen-git", &workflow, "Git"),
        ("branches", "", "screen-branches", &workflow, "Branches"),
        ("memory", "", "memory", &memory, "Memories"),
        ("sot", "", "sot", &memory, "Keywords"),
        ("help", "keys", "screen-help-keys", &help, "Keys"),
        ("doctor", "", "screen-doctor", &help, "Health"),
        ("help", "", "screen-help-keys", &help, "Keys"),
    ];
    for (name, args, id, want, current) in cases {
        let events = command(&mut front, name, args).await;
        let menu = menu_at(&events, id).unwrap_or_else(|| panic!("/{name} {args} opens {id}: {events:?}"));
        assert_eq!(labels(&menu.tabs), want, "{id}");
        assert!(menu.tabs.iter().all(|t| !t.run.trim().is_empty()), "{id}: every tab runs a command: {:?}", menu.tabs);
        let mut runs: Vec<String> = menu.tabs.iter().map(|t| words(&t.run)).collect();
        runs.sort();
        runs.dedup();
        assert_eq!(runs.len(), want.len(), "{id}: the tabs run different commands: {:?}", menu.tabs);
        if !current.is_empty() {
            assert_eq!(menu.tabs.get(menu.tab).map(|t| t.label.as_str()), Some(current), "{id}: the open tab");
        }
    }
    // The gate lists its decisions only when there are some; when it opens, it has the tabs of the workflow.
    let gate = command(&mut front, "gate", "").await;
    if let Some(menu) = menu_at(&gate, "gate") {
        assert_eq!(labels(&menu.tabs), workflow);
    }
    // The roles editor is a menu of its own and has none.
    let editor = command(&mut front, "workflow-global", "").await;
    let first = editor.iter().find_map(|e| match e {
        Event::Menu { tabs, .. } => Some(tabs.clone()),
        _ => None,
    });
    assert_eq!(first, Some(Vec::new()), "the roles editor has no tabs: {editor:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn mode_row_runs_mode() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let opened = command(&mut front, "permissions", "").await;
    let menu = menu_at(&opened, "screen-permissions").expect("/permissions opens a screen");
    let mode = menu.rows.first().expect("the Mode row");
    let control = mode.control.clone().expect("the Mode row is a slider");
    let auto = stop_index(&control, "auto");

    let events = menu_action(&mut front, "screen-permissions", Some(mode.key.as_str()), &control.key, Some("auto")).await;
    assert!(events.iter().any(|e| matches!(e, Event::ModeChanged { mode: PermissionMode::Auto })), "{events:?}");
    let again = menu_at(&events, "screen-permissions").expect("the screen is built again");
    let row = again.rows.first().expect("the Mode row is still first");
    assert_eq!(row.control.as_ref().and_then(|c| c.current), Some(auto), "the new mode shows: {row:?}");
    assert_eq!(again.selected.as_deref(), Some(mode.key.as_str()), "the cursor stays on the row");
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
}

fn block(sig: &str) -> String {
    format!(
        "\n[[approval]]\nid = \"{}\"\nsig = \"{sig}\"\nclass = \"shell_safe\"\nstate = \"approved\"\ncount = 2\nlast = \"2026-12-01\"\n",
        entry_id(sig)
    )
}

#[tokio::test]
async fn learned_approval_is_removed() {
    let env = Env::new();
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let store = LearnedStore::open(&prepared.project.root, &env.teff_home(), &prepared.project.id);
    let sig = "echo seeded";
    let id = entry_id(sig);
    let file = prepared.project.root.join(".teff").join("permissions.toml");
    std::fs::create_dir_all(prepared.project.root.join(".teff")).unwrap();
    std::fs::write(&file, format!("version = 1\n{}", block(sig))).unwrap();
    store.accept_changed().unwrap();

    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let opened = command(&mut front, "permissions", "").await;
    let menu = menu_at(&opened, "screen-permissions").expect("/permissions opens a screen");
    let row = row_with(&menu.rows, &id).unwrap_or_else(|| panic!("a row for the learned approval {id}: {:?}", menu.rows));

    let events = menu_action(&mut front, "screen-permissions", Some(row.key.as_str()), "d", None).await;
    let again = menu_at(&events, "screen-permissions").expect("the screen is built again");
    assert!(row_with(&again.rows, &id).is_none(), "the approval is gone from the screen: {:?}", again.rows);
    assert!(errors(&events).is_empty(), "{events:?}");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(!text.contains(&id), "the file no longer holds the entry: {text}");
    finish(front, handle).await;
}

fn git_in(root: &Path, args: &[&str]) -> bool {
    Process::new("git").arg("-C").arg(root).args(args).output().is_ok_and(|o| o.status.success())
}

/// A repository on `main` with a branch `feat/a`; false when git cannot run here.
fn repo(root: &Path) -> bool {
    let steps: [&[&str]; 6] = [
        &["init", "-b", "main"],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["config", "core.autocrlf", "false"],
        &["config", "core.safecrlf", "false"],
    ];
    if !steps.iter().all(|s| git_in(root, s)) {
        eprintln!("skip: git cannot run here");
        return false;
    }
    std::fs::write(root.join("initial.rs"), "fn main() {}\n").unwrap();
    git_in(root, &["add", "initial.rs"]) && git_in(root, &["commit", "-m", "chore: initial"]) && git_in(root, &["branch", "feat/a"])
}

#[tokio::test]
async fn branch_toggle_runs_neverprune() {
    let env = Env::new();
    if !repo(&env.root) {
        return;
    }
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let opened = command(&mut front, "branches", "").await;
    let menu = menu_at(&opened, "screen-branches").expect("/branches opens a screen");
    let row = row_with(&menu.rows, "feat/a").unwrap_or_else(|| panic!("a row for feat/a: {:?}", menu.rows));
    let control = row.control.clone().expect("a branch row has the neverprune toggle");
    assert_eq!(control.kind, ControlKind::Toggle);
    let key = row.key.clone();

    for value in ["true", "false"] {
        let at = stop_index(&control, value);
        let events = menu_action(&mut front, "screen-branches", Some(key.as_str()), &control.key, Some(value)).await;
        assert!(errors(&events).is_empty(), "neverprune {value}: {events:?}");
        let again = menu_at(&events, "screen-branches").expect("the screen is built again");
        let row = row_with(&again.rows, "feat/a").expect("the branch is still listed");
        assert_eq!(row.control.as_ref().and_then(|c| c.current), Some(at), "neverprune {value}: {row:?}");
        assert_eq!(again.selected.as_deref(), Some(key.as_str()), "the cursor stays on the branch");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn workflow_opens_waves_and_keeps_the_editor() {
    let registry = registry_of(&["config", "provider"]);
    assert_eq!(registry.route("workflow", ""), pair("waves", ""));
    assert_eq!(registry.route("workflow-global", ""), pair("workflow-global", ""));

    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let waves = findings(&command(&mut front, "waves", "").await);
    let inline = findings(&command(&mut front, "workflow", "").await);
    assert!(!waves.is_empty() && inline == waves, "a bare /workflow prints the waves: {inline:?} {waves:?}");

    screens(&mut front, true).await;
    let events = command(&mut front, "workflow", "").await;
    assert!(menu_at(&events, "screen-waves").is_some(), "a bare /workflow opens the waves screen: {events:?}");
    let editor = command(&mut front, "workflow-global", "").await;
    assert!(menu_ids(&editor).iter().all(|id| id != "screen-waves"), "{editor:?}");
    assert!(!menu_ids(&editor).is_empty(), "/workflow-global opens the roles editor: {editor:?}");
    finish(front, handle).await;
}

/// The lines of the view up to the next section after the first.
fn first_section(view: &StatsView) -> (String, usize) {
    let head = view.lines.first().map(|l| (l.section, l.label.clone())).unwrap_or_default();
    assert!(head.0, "the first line is a section: {:?}", view.lines);
    let body = view.lines.iter().skip(1).take_while(|l| !l.section).count();
    (head.1, body)
}

#[tokio::test]
async fn context_screen_has_scopes_and_period() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens(&mut front, true).await;
    let events = command(&mut front, "context", "").await;
    let view = stats_views(&events).pop().expect("/context opens the stats view");
    assert_eq!(labels(&view.tabs), ["Session", "Project", "Everything"]);
    let runs: Vec<String> = view.tabs.iter().map(|t| words(&t.run)).collect();
    assert_eq!(runs, ["context session", "context project", "context everything"]);
    assert_eq!(view.tab, 0);
    let (title, body) = first_section(&view);
    assert_eq!(title.to_lowercase(), "context", "Session starts with the context section");
    assert_eq!(body, 8, "seven categories and the total: {:?}", view.lines);
    let period = view.period.clone().expect("the period is a slider");
    assert_eq!(period.kind, ControlKind::Slider);
    assert!(period.stops.len() >= 2, "{period:?}");

    let project = stats_views(&command(&mut front, "context", "project").await).pop().expect("/context project");
    assert_eq!(project.tab, 1);
    let everything = stats_views(&command(&mut front, "context", "everything").await).pop().expect("/context everything");
    assert_eq!(everything.tab, 2);
    let stats = stats_views(&command(&mut front, "stats", "").await).pop().expect("/stats opens the same screen");
    assert_eq!(labels(&stats.tabs), ["Session", "Project", "Everything"]);

    // A period saved with the key `period` changes the window.
    let other = (period.current.unwrap_or(0) + 1) % period.stops.len();
    let value = period.stops[other].value.clone();
    let saved = menu_action(&mut front, &view.menu, None, "period", Some(value.as_str())).await;
    let again = stats_views(&saved).pop().expect("the view is sent again");
    assert_eq!(again.period.and_then(|p| p.current), Some(other), "{saved:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn help_lists_listed_commands_and_explains_all() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "help", "").await;
    let lines = said_lines(&events);
    let tops: Vec<&str> = lines.iter().filter(|l| l.starts_with('/')).map(|l| l.split("  ").next().unwrap_or_default()).collect();
    let want: Vec<String> = PRIMARIES.iter().map(|p| format!("/{p}")).collect();
    assert_eq!(tops, want, "{lines:?}");
    let children: Vec<&str> = lines.iter().filter(|l| l.starts_with("  /")).map(|l| l.split("  ").nth(1).unwrap_or_default()).collect();
    let listed: Vec<String> =
        CHILDREN.iter().flat_map(|(p, kids)| kids.iter().map(move |k| format!("/{p} {k}"))).collect();
    assert_eq!(children, listed, "the listed children, each under its command: {lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("  /session ") && !l.starts_with("  /model ")), "{lines:?}");

    let stats = command(&mut front, "help", "stats").await;
    let one = findings(&stats);
    assert_eq!(one.len(), 1, "{one:?}");
    assert!(one[0].starts_with("/stats"), "{one:?}");
    assert!(errors(&stats).is_empty(), "{stats:?}");
    finish(front, handle).await;
}
