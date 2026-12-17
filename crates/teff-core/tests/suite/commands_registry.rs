//! The registry: registration rules, lookup, `/help`, unknown commands, and menu routing.

use crate::commands_common;

use std::sync::{Arc, Mutex};

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{
    Command, CommandSpec, Registry, close_menu, menu_key, menu_row, open_menu, say,
};
use teff_core::engine::CommandCx;
use teff_core::protocol::{CommandKind, Event, Menu, MenuAct};
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_core::session::Approvals;

/// Opens a menu on `/probe`, records every key it gets, closes itself on `q`.
struct Probe {
    spec: CommandSpec,
    seen: Arc<Mutex<Vec<MenuAct>>>,
}

impl Probe {
    fn new(name: &str, aliases: &[&str], seen: Arc<Mutex<Vec<MenuAct>>>) -> Self {
        let mut spec = CommandSpec::new(name, "a probe", "/probe");
        spec.aliases = aliases.iter().map(|a| (*a).to_string()).collect();
        Probe { spec, seen }
    }
}

impl Command for Probe {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if args == "say" {
                say(cx, "probe says hi");
                return;
            }
            open_menu(
                cx,
                &self.spec.name,
                Menu {
                    menu: "probe-menu".into(),
                    title: "Probe".into(),
                    columns: vec!["name".into()],
                    rows: vec![menu_row("a", vec!["a".into()]), menu_row("b", vec!["b".into()])],
                    keys: vec![menu_key("q", "quit"), menu_key("esc", "close")],
                    footer: None,
                    selected: Some("b".into()),
                    ..Menu::default()
                },
            );
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.seen.lock().unwrap().push(act.clone());
            if act.key == "q" {
                close_menu(cx, &act.menu);
            }
        })
    }
}

fn session_with_probe(env: &Env) -> (teff_core::protocol::FrontEnd, teff_core::session::SessionHandle, Arc<Mutex<Vec<MenuAct>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probe = Arc::new(Probe::new("probe", &["pr"], seen.clone()));
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.get::<Registry>().expect("the registry is installed").register(probe);
    });
    (front, handle, seen)
}

#[test]
#[should_panic(expected = "two commands are named /probe")]
fn a_duplicate_name_panics_at_registration() {
    let registry = Registry::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Probe::new("probe", &[], seen.clone())));
    registry.register(Arc::new(Probe::new("probe", &[], seen)));
}

#[test]
#[should_panic(expected = "two commands are named /pr")]
fn an_alias_that_is_taken_panics_at_registration() {
    let registry = Registry::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Probe::new("probe", &["pr"], seen.clone())));
    registry.register(Arc::new(Probe::new("other", &["pr"], seen)));
}

#[test]
#[should_panic(expected = "longer than 60 characters")]
fn a_long_summary_panics_at_registration() {
    let registry = Registry::new();
    let mut probe = Probe::new("probe", &[], Arc::new(Mutex::new(Vec::new())));
    probe.spec.summary = "x".repeat(61);
    registry.register(Arc::new(probe));
}

#[test]
fn specs_are_sorted_and_lookup_takes_names_and_aliases() {
    let registry = Registry::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Probe::new("zeta", &["z"], seen.clone())));
    registry.register(Arc::new(Probe::new("alpha", &[], seen)));
    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert_eq!(names, ["alpha", "zeta"]);
    assert_eq!(registry.find("z").unwrap().spec().name, "zeta");
    assert!(registry.find("nope").is_none());
    assert_eq!(registry.nearest("alpa"), ["alpha"]);
}

#[tokio::test]
async fn the_command_list_follows_session_started_and_holds_every_command() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    let (_, events) = start(&mut front).await;
    let Event::CommandList { commands } = events.last().unwrap() else {
        panic!("no command list");
    };
    // Primaries first (a bare / shows these and nothing else), then children, then every
    // other command as a hidden row, sorted by name.
    let kinds: Vec<(CommandKind, bool)> = commands.iter().map(|c| (c.kind, c.hidden)).collect();
    let first_hidden = kinds.iter().position(|(_, hidden)| *hidden).expect("hidden rows");
    assert!(kinds[..first_hidden].iter().all(|(_, hidden)| !hidden), "{kinds:?}");
    let visible: Vec<&str> = commands
        .iter()
        .filter(|c| c.kind == CommandKind::Command && !c.hidden)
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(visible[0], "new");
    assert_eq!(visible[1], "resume");
    assert_eq!(visible[2], "rename");
    assert_eq!(visible[3], "model");
    assert_eq!(visible[4], "settings");
    assert!(!visible.contains(&"session"), "/session runs but is not listed: {visible:?}");
    assert!(visible.contains(&"help") && !visible.contains(&"probe"), "{visible:?}");
    let hidden: Vec<&str> = commands.iter().filter(|c| c.hidden).map(|c| c.name.as_str()).collect();
    let mut sorted = hidden.clone();
    sorted.sort_unstable();
    assert_eq!(hidden, sorted, "the hidden rows are sorted by name");
    for want in [
        "help", "config", "mode", "stats", "compact", "handoff", "clear", "new", "resume", "quit", "init",
        "hooks", "session", "output-style", "output-style-efficient", "output-style-descriptive", "probe",
    ] {
        assert!(commands.iter().any(|c| c.name == want), "missing /{want}");
    }
    for old in ["config", "mode", "stats", "clear", "init", "hooks", "probe", "output-style"] {
        assert!(hidden.contains(&old), "/{old} is a hidden row: {hidden:?}");
    }
    assert!(commands.iter().all(|c| !c.summary.is_empty() && c.summary.chars().count() <= 60));
    finish(front, handle).await;
}

#[tokio::test]
async fn help_lists_the_primaries_and_prints_usage_for_one() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    start(&mut front).await;

    let lines = findings(&command(&mut front, "help", "").await);
    assert!(lines.iter().any(|l| l == "/model  Choose the models"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "/help  Keys, commands and a health check"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "/new  Start a fresh session"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "  /mcp add  Add an MCP server"), "{lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("/session") && !l.starts_with("  /model ")), "unlisted names are not printed: {lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("/probe") && !l.starts_with("/mode ")), "old names are hidden: {lines:?}");
    assert_eq!(lines.last().unwrap(), "Every old command name still works; /help NAME shows one");

    let usage = findings(&command(&mut front, "help", "mode").await);
    assert_eq!(usage.len(), 1);
    assert!(usage[0].starts_with("/mode [manual|auto|yolo]"), "{usage:?}");

    let hidden = findings(&command(&mut front, "help", "probe").await);
    assert!(hidden[0].starts_with("/probe  a probe"), "{hidden:?}");

    let alias = findings(&command(&mut front, "help", "/pr").await);
    assert!(alias[0].contains("(also /pr)") || alias[0].starts_with("/probe"), "{alias:?}");

    let unknown = errors(&command(&mut front, "help", "nosuch").await);
    assert!(unknown[0].contains("unknown command /nosuch"), "{unknown:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn an_unknown_command_names_the_nearest_ones() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    start(&mut front).await;

    let near = errors(&command(&mut front, "hlep", "").await);
    assert!(near[0].contains("unknown command /hlep"), "{near:?}");
    assert!(near[0].contains("/help"), "{near:?}");

    let far = errors(&command(&mut front, "qqqqqqqqqq", "").await);
    assert_eq!(far, ["unknown command /qqqqqqqqqq"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_menu_key_reaches_the_owning_command_and_esc_closes() {
    let env = Env::new();
    let (mut front, handle, seen) = session_with_probe(&env);
    start(&mut front).await;

    // by alias
    let opened = command(&mut front, "pr", "").await;
    assert!(menu_event(&opened, "probe-menu").is_some());

    let events = menu_action(&mut front, "probe-menu", Some("a"), "x", Some("typed")).await;
    assert!(events.is_empty(), "{events:?}");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].menu, "probe-menu");
        assert_eq!(seen[0].row.as_deref(), Some("a"));
        assert_eq!(seen[0].key, "x");
        assert_eq!(seen[0].input.as_deref(), Some("typed"));
    }

    // a command can close its own menu
    let closed = menu_action(&mut front, "probe-menu", Some("b"), "q", None).await;
    assert!(closed.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "probe-menu")));

    // esc always closes, after the handler ran
    command(&mut front, "probe", "").await;
    let before = seen.lock().unwrap().len();
    let esc = menu_action(&mut front, "probe-menu", None, "esc", None).await;
    assert_eq!(seen.lock().unwrap().len(), before + 1, "the handler saw the esc");
    assert!(esc.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "probe-menu")));

    // the menu is gone: a late key is answered with a close and never reaches the command
    let late = menu_action(&mut front, "probe-menu", Some("a"), "x", None).await;
    assert!(late.iter().any(|e| matches!(e, Event::MenuClosed { .. })), "{late:?}");
    assert_eq!(seen.lock().unwrap().len(), before + 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn say_emits_a_finished_finding() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    start(&mut front).await;
    let lines = findings(&command(&mut front, "probe", "say").await);
    assert_eq!(lines, ["probe says hi"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_unique_prefix_runs_its_command_and_an_ambiguous_one_lists_the_candidates() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    start(&mut front).await;

    // `/prob` fits only /probe
    let lines = findings(&command(&mut front, "prob", "say").await);
    assert_eq!(lines, ["probe says hi"]);
    // `/hoo` fits only /hooks
    let events = command(&mut front, "hoo", "").await;
    let Some(Event::Menu { empty, .. }) = menu_event(&events, "hooks") else { panic!("/hoo opens the hooks menu: {events:?}") };
    assert_eq!(empty.as_ref().map(|e| e.status.as_str()), Some("No hooks yet."), "{events:?}");

    // `/mod` fits /mode and /model; /mode is a hidden name, so it is /model and it runs
    let events = command(&mut front, "mod", "list").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(findings(&events).iter().any(|l| l.contains("orchestrator")), "/model lists its roles: {events:?}");
    // `/neverprune` fits only hidden names: nothing runs, both are named
    let events = command(&mut front, "neverprune", "").await;
    assert!(findings(&events).is_empty(), "{events:?}");
    let err = errors(&events);
    assert_eq!(err, ["/neverprune fits several commands: /neverprune-false, /neverprune-true"], "{err:?}");
    finish(front, handle).await;
}

#[test]
fn resolve_prefers_an_exact_name_and_takes_aliases() {
    let registry = Registry::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    registry.register(Arc::new(Probe::new("output-style", &[], seen.clone())));
    registry.register(Arc::new(Probe::new("output-style-efficient", &["ose"], seen.clone())));
    assert_eq!(registry.resolve("output-style").ok().unwrap().spec().name, "output-style");
    assert_eq!(registry.resolve("os").ok().unwrap().spec().name, "output-style-efficient");
    let both = registry.resolve("output").err().unwrap();
    assert_eq!(both, ["output-style", "output-style-efficient"]);
    assert!(registry.resolve("zzz").err().unwrap().is_empty());
    assert!(registry.resolve("").is_err());
}

#[tokio::test]
async fn the_command_list_carries_each_commands_arguments() {
    let env = Env::new();
    let (mut front, handle, _) = session_with_probe(&env);
    let (_, events) = start(&mut front).await;
    let Event::CommandList { commands } = events.last().unwrap() else {
        panic!("no command list");
    };
    let args = |name: &str| -> Vec<String> {
        commands
            .iter()
            .find(|c| c.name == name && c.kind == CommandKind::Command)
            .map(|c| c.args.clone())
            .unwrap_or_default()
    };
    // A command's args are its listed children; a hidden row keeps the command's own.
    assert_eq!(args("workflow"), ["waves", "gate", "git", "branches"]);
    assert_eq!(args("help"), ["keys", "commands"], "/doctor is registered by the binary only, so /help health is not offered");
    assert_eq!(args("memory"), ["compile", "keywords"]);
    assert!(
        !args("model").iter().any(|a| ["main", "orchestrator", "implementor", "worker", "reviewer", "utility", "decision"].contains(&a.as_str())),
        "the role words are not offered after /model: {:?}",
        args("model")
    );
    assert_eq!(args("mode"), ["manual", "auto", "yolo"]);
    assert_eq!(args("output-style"), ["efficient", "descriptive"]);
    finish(front, handle).await;
}
