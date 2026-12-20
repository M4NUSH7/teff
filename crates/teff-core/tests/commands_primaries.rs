//! The 17 listed commands: the table (through the rows the client gets), `Registry::route`,
//! the prefix rule, `/session`, and `/help`.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry, say};
use teff_core::engine::{CommandCx, Commands};
use teff_core::protocol::{CommandInfo, CommandKind, Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};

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

fn route(registry: &Registry, name: &str, args: &str) -> (String, String) {
    registry.route(name, args)
}

fn pair(name: &str, args: &str) -> (String, String) {
    (name.to_string(), args.to_string())
}

const PRIMARIES: [&str; 17] = [
    "new", "resume", "rename", "model", "settings", "compact", "providers", "agents", "context", "permissions", "memory",
    "skills", "mcp", "workflow", "handoff", "help", "quit",
];

/// The summaries of the 17, in the same order.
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

/// The children each of the 17 lists (with the binary's commands registered).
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

/// The first-argument words each primary offers after its name: every child, listed or not.
const ROW_ARGS: [(&str, &[&str]); 6] = [
    ("providers", &["add", "check", "remove", "decisions"]),
    ("agents", &["list", "orchestrator", "stop", "reply", "batch", "direct"]),
    ("memory", &["show", "compile", "sot", "keywords"]),
    ("mcp", &["add", "remove", "list"]),
    ("workflow", &["waves", "gate", "git", "branches", "neverprune", "roles"]),
    ("help", &["keys", "commands", "doctor", "health"]),
];

/// The children of each command that routes, listed or not: those of today and the six that are new.
const ALL_CHILDREN: [(&str, usize); 12] = [
    ("model", 7),
    ("settings", 6),
    ("session", 5),
    ("context", 3),
    ("agents", 6),
    ("workflow", 5),
    ("memory", 4),
    ("skills", 3),
    ("mcp", 3),
    ("providers", 5),
    ("permissions", 5),
    ("help", 4),
];

#[tokio::test]
async fn the_rows_hold_the_sixteen_commands_in_order_with_their_listed_children() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;

    let primaries: Vec<&CommandInfo> =
        rows.iter().filter(|r| r.kind == CommandKind::Command && !r.hidden).collect();
    let names: Vec<&str> = primaries.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, PRIMARIES, "a bare / lists the seventeen commands and nothing else");
    let summaries: Vec<&str> = primaries.iter().map(|r| r.summary.as_str()).collect();
    assert_eq!(summaries, SUMMARIES);
    for (primary, children) in CHILDREN {
        let row = primaries.iter().find(|r| r.name == primary).unwrap();
        if let Some((_, accepted)) = ROW_ARGS.iter().find(|(name, _)| *name == primary) {
            let want: Vec<String> = accepted.iter().map(|word| (*word).to_string()).collect();
            assert_eq!(row.args, want, "/{primary}: the args are the words the page lists after it");
        }
        let child_rows: Vec<&str> = rows
            .iter()
            .filter(|r| r.kind == CommandKind::Child && r.parent.as_deref() == Some(primary))
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(child_rows, children, "/{primary}: one child row each, in order, and no unlisted child");
    }
    for row in rows.iter().filter(|r| matches!(r.kind, CommandKind::Command | CommandKind::Child) && !r.hidden) {
        let what = format!("{:?} {}", row.parent, row.name);
        assert!(!row.summary.is_empty() && row.summary.chars().count() <= 60, "{what}: {:?}", row.summary);
        assert!((3..=8).contains(&row.keywords.len()), "{what}: {:?}", row.keywords);
        assert!(row.keywords.iter().all(|k| *k == k.to_lowercase() && !k.is_empty()), "{what}: {:?}", row.keywords);
        assert!(row.canonical.is_none(), "{what}");
    }
    let model = primaries.iter().find(|r| r.name == "model").unwrap();
    assert!(model.keywords.iter().any(|k| k == "llm"));
    finish(front, handle).await;
}

#[tokio::test]
async fn hidden_commands_are_rows_that_point_at_the_child_they_belong_to() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    let hidden = |name: &str| rows.iter().find(|r| r.hidden && r.name == name).unwrap_or_else(|| panic!("no hidden row /{name}"));

    // The command a hidden name belongs to: the first word of its canonical text.
    let belongs_to = |name: &str| hidden(name).canonical.as_deref().and_then(|c| c.split(' ').next().map(str::to_string));

    assert!(!rows.iter().any(|r| r.name == "clear"), "/clear is no command");
    assert!(!rows.iter().any(|r| r.hidden && r.name == "new"), "/new is a listed command, not a hidden row");
    // The old settings pages of the model have no place: every model row passes its words through.
    for old in ["agent-config", "agent-config-worker", "agent-config-default", "output-style-efficient", "workflow-global"] {
        assert_eq!(hidden(old).canonical, None, "/{old}");
    }
    assert_eq!(hidden("config").canonical.as_deref(), Some("settings"));
    assert_eq!(hidden("provider").canonical.as_deref(), Some("providers"));
    // Names that belong to a listed command, or to a child of one that is no longer listed.
    for (name, command) in [
        ("mode", "permissions"),
        ("doctor", "help"),
        ("orchestrator-kill", "agents"),
        ("providers-decisions", "providers"),
    ] {
        assert_eq!(belongs_to(name).as_deref(), Some(command), "/{name}");
    }
    assert_eq!(hidden("mode").args, ["manual", "auto", "yolo"], "a hidden row keeps its own args");
    for loose in ["shell", "init", "handoff-next"] {
        let row = hidden(loose);
        assert_eq!(row.canonical, None, "/{loose} belongs to no child");
        assert!(row.parent.is_none() && !row.summary.is_empty());
    }
    // No primary is hidden and no hidden command is a primary.
    assert!(rows.iter().filter(|r| r.hidden).all(|r| !PRIMARIES.contains(&r.name.as_str())));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_wipe_and_decision_rows_exist_only_when_the_commands_are_registered() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    for gone in ["wipe-credentials", "providers-decisions", "provider", "doctor"] {
        assert!(!rows.iter().any(|r| r.name == gone), "/{gone} is not registered here");
    }
    let names: Vec<&str> =
        rows.iter().filter(|r| r.kind == CommandKind::Command && !r.hidden).map(|r| r.name.as_str()).collect();
    assert!(!names.contains(&"providers"), "providers runs /provider, which is not registered: {names:?}");
    assert!(names.contains(&"model") && names.contains(&"help"), "{names:?}");
    assert!(!rows.iter().any(|r| r.parent.as_deref() == Some("providers")));
    assert!(!rows.iter().any(|r| r.parent.as_deref() == Some("help") && matches!(r.name.as_str(), "doctor" | "health")));
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    let rows = list(&mut front).await;
    for there in ["add", "check", "remove"] {
        let row = rows.iter().find(|r| r.kind == CommandKind::Child && r.parent.as_deref() == Some("providers") && r.name == there);
        assert!(row.is_some(), "/providers {there} is listed");
    }
    assert!(rows.iter().any(|r| r.parent.as_deref() == Some("help") && r.name == "health"), "/help health shows with /doctor registered");
    for gone in ["wipe-credentials", "decisions"] {
        assert!(!rows.iter().any(|r| r.kind == CommandKind::Child && r.name == gone), "/providers {gone} is not listed");
    }
    assert!(rows.iter().any(|r| r.hidden && r.name == "wipe-credentials"));
    finish(front, handle).await;
}

#[test]
fn a_bare_primary_a_pass_child_and_a_target_child_route_differently() {
    let r = registry_of(&["config", "neverprune-true", "neverprune-false"]);
    // Bare: the word is dropped.
    assert_eq!(route(&r, "agents", "list"), pair("agents", ""));
    assert_eq!(route(&r, "context", "usage"), pair("context", ""));
    assert_eq!(route(&r, "memory", "show"), pair("memory", ""));
    assert_eq!(route(&r, "mcp", "list"), pair("mcp", ""));
    assert_eq!(route(&r, "permissions", "rules"), pair("permissions", ""));
    // Pass: the word stays.
    assert_eq!(route(&r, "model", "worker"), pair("model", "worker"));
    assert_eq!(route(&r, "model", "main"), pair("model", "main"));
    assert_eq!(route(&r, "skills", "hide git-rebase"), pair("skills", "hide git-rebase"));
    assert_eq!(route(&r, "mcp", "add x --url y"), pair("mcp", "add x --url y"));
    assert_eq!(route(&r, "help", "keys"), pair("help", "keys"));
    assert_eq!(route(&r, "settings", "output"), pair("config", "output"));
    assert_eq!(route(&r, "providers", "add acme"), pair("provider", "add acme"));
    // To: the target takes the name, the rest follows.
    assert_eq!(route(&r, "session", "new"), pair("new", ""));
    assert_eq!(route(&r, "session", "resume abc"), pair("resume", "abc"));
    assert_eq!(route(&r, "session", "compact"), pair("compact", ""));
    assert_eq!(route(&r, "session", "handoff"), pair("handoff", ""));
    assert_eq!(route(&r, "session", "quit"), pair("quit", ""));
    assert_eq!(route(&r, "context", "budget"), pair("budget", ""));
    assert_eq!(route(&r, "context", "stats week"), pair("stats", "week"));
    assert_eq!(route(&r, "agents", "direct fix the build"), pair("direct", "fix the build"));
    assert_eq!(route(&r, "agents", "stop 2"), pair("orchestrator-kill", "2"));
    assert_eq!(route(&r, "agents", "orchestrator 2"), pair("orchestrator", "2"));
    assert_eq!(route(&r, "agents", "reply 4 yes"), pair("reply", "4 yes"));
    assert_eq!(route(&r, "agents", "batch run f.txt"), pair("batch", "run f.txt"));
    assert_eq!(route(&r, "workflow", "waves"), pair("waves", ""));
    assert_eq!(route(&r, "workflow", "gate"), pair("gate", ""));
    assert_eq!(route(&r, "workflow", "git"), pair("git", ""));
    assert_eq!(route(&r, "workflow", "branches"), pair("branches", ""));
    assert_eq!(route(&r, "memory", "compile"), pair("compile-memory", ""));
    assert_eq!(route(&r, "memory", "sot"), pair("sot", ""));
    assert_eq!(route(&r, "permissions", "mode manual"), pair("mode", "manual"));
    assert_eq!(route(&r, "help", "doctor"), pair("doctor", ""));
    assert_eq!(route(&r, "providers", "decisions"), pair("providers-decisions", ""));
    assert_eq!(route(&r, "providers", "wipe-credentials"), pair("wipe-credentials", ""));
    // The children that are new: the three modes and the keywords go to their command.
    assert_eq!(route(&r, "permissions", "manual"), pair("mode", "manual"));
    assert_eq!(route(&r, "permissions", "auto"), pair("mode", "auto"));
    assert_eq!(route(&r, "permissions", "yolo"), pair("mode", "yolo"));
    assert_eq!(route(&r, "memory", "keywords"), pair("sot", ""));
    assert_eq!(route(&r, "help", "health"), pair("doctor", ""));
    assert_eq!(route(&r, "help", "commands").0, "help", "the list of today is the help command's");
    // A bare /workflow opens the waves; the roles editor keeps its own name.
    assert_eq!(route(&r, "workflow", ""), pair("waves", ""));
    assert_eq!(route(&r, "workflow", "roles"), pair("workflow", ""), "the roles editor of the project");
    assert_eq!(route(&r, "workflow-global", ""), pair("workflow-global", ""));
}

#[test]
fn the_neverprune_child_glues_its_next_word_to_the_target() {
    let r = registry_of(&["neverprune-true", "neverprune-false"]);
    assert_eq!(route(&r, "workflow", "neverprune true"), pair("neverprune-true", ""));
    assert_eq!(route(&r, "workflow", "neverprune false x"), pair("neverprune-false", "x"));
    assert_eq!(route(&r, "workflow-neverprune", "true"), pair("neverprune-true", ""));
    assert_eq!(route(&r, "workflow:neverprune", "false"), pair("neverprune-false", ""));
    // Nothing to glue: the bare name, which the prefix rule then reports.
    assert_eq!(route(&r, "workflow", "neverprune"), pair("neverprune", ""));
}

#[test]
fn a_primary_alone_or_with_an_unknown_word_runs_as_itself() {
    let r = registry_of(&["config", "provider"]);
    for (name, runs) in [
        ("settings", "config"),
        ("config", "config"),
        ("providers", "provider"),
        ("login", "provider"),
        ("provider", "provider"),
        ("model", "model"),
        ("session", "session"),
        ("workflow", "waves"),
    ] {
        assert_eq!(route(&r, name, ""), pair(runs, ""), "/{name}");
    }
    assert_eq!(route(&r, "agents", "3"), pair("agents", "3"), "a number is not a child");
    assert_eq!(route(&r, "session", "new1"), pair("session", "new1"));
    assert_eq!(route(&r, "login", "add acme"), pair("provider", "add acme"));
    assert_eq!(route(&r, "config", "models"), pair("config", "models"));
}

#[test]
fn the_dash_and_colon_forms_equal_the_space_form() {
    let r = registry_of(&["config", "provider"]);
    for (primary, child, rest) in [
        ("session", "new", ""),
        ("session", "resume", "abc"),
        ("agents", "direct", "x y"),
        ("agents", "stop", "2"),
        ("context", "budget", ""),
        ("settings", "output", ""),
        ("model", "worker", ""),
        ("providers", "decisions", ""),
        ("help", "keys", ""),
        ("memory", "compile", ""),
    ] {
        let word = format!("{child} {rest}");
        let spaced = route(&r, primary, word.trim());
        for sep in ['-', ':'] {
            let name = format!("{primary}{sep}{child}");
            assert_eq!(route(&r, &name, rest), spaced, "/{name} {rest}");
        }
    }
}

#[test]
fn a_registered_name_beats_a_split() {
    let r = registry_of(&[
        "providers-decisions", "output-style-efficient", "neverprune-true", "agent-config-worker", "help-keys",
        "config",
    ]);
    for name in ["providers-decisions", "output-style-efficient", "neverprune-true", "agent-config-worker", "help-keys"] {
        assert_eq!(route(&r, name, "x"), pair(name, "x"), "/{name}");
    }
    // The same split with no registered name is routed.
    let bare = registry_of(&["config"]);
    assert_eq!(route(&bare, "help-keys", ""), pair("help", "keys"));
    assert_eq!(route(&bare, "settings-output", ""), pair("config", "output"));
}

#[test]
fn anything_else_is_returned_unchanged() {
    let r = registry_of(&["config"]);
    for (name, args) in [
        ("nosuch", "a b"),
        ("sessions-new", ""),
        ("session-newx", ""),
        ("session-", ""),
        ("session:", ""),
        ("agent-config-worker", ""),
        ("neverprune", ""),
        ("zz-sentinel", ""),
        ("", ""),
    ] {
        assert_eq!(route(&r, name, args), pair(name, args), "/{name}");
    }
}

#[test]
fn canonical_follows_the_route() {
    let r = registry_of(&["config", "new", "direct", "orchestrator-kill"]);
    assert_eq!(r.canonical("session-new").as_deref(), Some("new"));
    assert_eq!(r.canonical("settings").as_deref(), Some("config"));
    assert_eq!(r.canonical("agents-direct").as_deref(), Some("direct"));
    assert_eq!(r.canonical("agents:stop").as_deref(), Some("orchestrator-kill"));
    assert_eq!(r.canonical("nosuch"), None);
}

#[tokio::test]
async fn a_unique_prefix_prefers_the_visible_names() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    // `/mod` fits /mode and /model; /mode is hidden, so it is /model: the roles list.
    let events = command(&mut front, "mod", "list").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(findings(&events).iter().any(|l| l.contains("orchestrator")), "{events:?}");
    // The old rule still holds among hidden names.
    let err = errors(&command(&mut front, "neverprune", "").await);
    assert_eq!(err, ["/neverprune fits several commands: /neverprune-false, /neverprune-true"], "{err:?}");
    // Several visible names: they are the candidates.
    let several = errors(&command(&mut front, "s", "").await);
    assert_eq!(several.len(), 1, "{several:?}");
    let listed = several[0].strip_prefix("/s fits several commands: ").unwrap_or_else(|| panic!("{several:?}"));
    let candidates: Vec<&str> = listed.split(", ").collect();
    // `/session` is a command that still runs but is no longer listed, so it may or may not be named.
    for want in ["/scout", "/settings", "/skills"] {
        assert!(candidates.contains(&want), "{want} is a candidate: {several:?}");
    }
    assert!(candidates.iter().all(|c| ["/scout", "/session", "/settings", "/skills"].contains(c)), "{several:?}");
    assert!(candidates.windows(2).all(|w| w[0] < w[1]), "sorted: {several:?}");
    // A primary typed in full, with no command of that name, runs the one that implements it.
    assert!(errors(&command(&mut front, "settings", "").await).is_empty());
    // An unknown name still names the nearest.
    let near = errors(&command(&mut front, "hlep", "").await);
    assert!(near[0].contains("unknown command /hlep") && near[0].contains("/help"), "{near:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_engine_runs_agents_direct_x_as_the_direct_command() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = session_with(&env, &[], script.clone());
    start(&mut front).await;
    front
        .ops
        .send(Op::SlashCommand { name: "agents".into(), args: "direct fix the build".into() })
        .await
        .unwrap();
    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "the direct prompt started one turn");
    let sent: String = requests[0]
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| if let teff_provider::Part::Text(t) = p { Some(t.as_str()) } else { None })
        .collect::<Vec<_>>()
        .join("
");
    assert!(sent.contains("fix the build") && !sent.contains("direct fix"), "{sent}");
}

#[tokio::test]
async fn the_engine_runs_agents_stop_n_as_orchestrator_kill() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let said = errors(&command(&mut front, "agents", "stop 9").await);
    assert!(said.iter().any(|m| m.contains("no orchestrator orchestrator-9")), "{said:?}");
    let said = errors(&command(&mut front, "agents-stop", "9").await);
    assert!(said.iter().any(|m| m.contains("no orchestrator orchestrator-9")), "{said:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn session_new_runs_the_new_command() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    for (name, args) in [("session", "new"), ("session-new", ""), ("session:new", "")] {
        let events = command(&mut front, name, args).await;
        assert!(events.iter().any(|e| matches!(e, Event::SessionStarted { .. })), "/{name} {args}: {events:?}");
        assert!(errors(&events).is_empty(), "{events:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn session_opens_its_menu_and_enter_runs_a_child() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "session", "").await;
    let menu = menu_event(&events, "session").expect("/session opens its menu");
    let Event::Menu { columns, rows, keys, .. } = menu else { unreachable!() };
    assert_eq!(columns, &["command", "what"]);
    let keys: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(keys, ["enter", "esc"]);
    let table = menu_rows(menu);
    let ids: Vec<&str> = table.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(ids, ["new", "resume", "compact", "handoff", "quit"]);
    assert_eq!(rows.len(), 5);
    assert_eq!(table[0].1[0], "/session new");

    // Enter on `new` runs /new: a new session starts and the menu closes.
    let events = menu_action(&mut front, "session", Some("new"), "enter", None).await;
    assert!(events.iter().any(|e| matches!(e, Event::SessionStarted { .. })), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "session")), "{events:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn an_unknown_session_child_names_the_children() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let err = errors(&command(&mut front, "session", "new1").await);
    assert_eq!(err, ["/session does not take \"new1\". It takes: new, resume, compact, handoff, quit."], "{err:?}");
    let err = errors(&command(&mut front, "session", "bogus extra words").await);
    assert_eq!(err, ["/session does not take \"bogus\". It takes: new, resume, compact, handoff, quit."], "{err:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn help_prints_the_commands_with_their_listed_children_and_a_closing_line() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "help", "").await;
    assert!(sections(&events).is_empty(), "no groups any more: {events:?}");
    let lines = said_lines(&events);
    let tops: Vec<&str> =
        lines.iter().filter(|l| l.starts_with('/')).map(|l| l.split("  ").next().unwrap()).collect();
    let want: Vec<String> = PRIMARIES.iter().map(|p| format!("/{p}")).collect();
    assert_eq!(tops, want, "{lines:?}");
    for (name, summary) in PRIMARIES.iter().zip(SUMMARIES) {
        assert!(lines.contains(&format!("/{name}  {summary}")), "/{name}: {lines:?}");
    }
    assert!(lines.contains(&"  /mcp add  Add an MCP server".to_string()), "{lines:?}");
    assert!(lines.contains(&"  /providers add  Add a provider and its API key".to_string()), "{lines:?}");
    assert!(lines.contains(&"  /agents batch  Run a file of independent tasks as one batch".to_string()), "{lines:?}");
    let child_lines = lines.iter().filter(|l| l.starts_with("  /")).count();
    assert_eq!(child_lines, CHILDREN.iter().map(|(_, c)| c.len()).sum::<usize>(), "one line per listed child: {lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("  /model ") && !l.starts_with("  /session ")), "unlisted children are not printed: {lines:?}");
    let at = |p: &str| lines.iter().position(|l| l.starts_with(&format!("/{p}  "))).unwrap();
    assert!(lines[at("workflow") + 1].starts_with("  /workflow "), "children sit under their command");
    assert_eq!(lines.last().unwrap(), "Every old command name still works; /help NAME shows one");
    assert!(lines.iter().all(|l| !l.contains("wipe-credentials")), "ADR 0037: {lines:?}");
    assert!(lines.iter().all(|l| !l.starts_with("  /providers decisions")), "{lines:?}");
    // `/help commands` is the same list.
    let again = said_lines(&command(&mut front, "help", "commands").await);
    assert_eq!(again, lines);
    finish(front, handle).await;
}

#[tokio::test]
async fn help_name_finds_a_name_an_alias_a_hidden_name_or_a_child() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let one = findings(&command(&mut front, "help", "agent-config-worker").await);
    assert_eq!(one.len(), 1, "{one:?}");
    assert!(one[0].starts_with("/agent-config-worker  Customize the worker model"), "{one:?}");
    let mode = findings(&command(&mut front, "help", "/mode").await);
    assert!(mode[0].starts_with("/mode [manual|auto|yolo]"), "{mode:?}");
    let alias = findings(&command(&mut front, "help", "login").await);
    assert!(alias[0].starts_with("/providers") && alias[0].contains("(also /login, /provider)"), "{alias:?}");
    let settings = findings(&command(&mut front, "help", "config").await);
    assert!(settings[0].starts_with("/settings") && settings[0].contains("(also /config)"), "{settings:?}");
    let child = findings(&command(&mut front, "help", "session new").await);
    assert_eq!(child, ["/session new  Start a fresh session"], "{child:?}");
    let unknown = errors(&command(&mut front, "help", "nosuch").await);
    assert!(unknown[0].contains("unknown command /nosuch"), "{unknown:?}");
    let near = errors(&command(&mut front, "help", "hlep").await);
    assert!(near[0].contains("unknown command /hlep") && near[0].contains("/help"), "{near:?}");

    // The wipe command is never named by /help, not even when asked for.
    let asked = command(&mut front, "help", "wipe-credentials").await;
    let all: String = findings(&asked).into_iter().chain(errors(&asked)).collect::<Vec<_>>().join("\n");
    assert!(!all.contains("did you mean /wipe-credentials"), "{all}");
    let all = findings(&command(&mut front, "help", "providers wipe-credentials").await).join("\n");
    assert!(!all.contains("/providers wipe-credentials"), "{all}");
    finish(front, handle).await;
}

#[tokio::test]
async fn help_keys_prints_the_keys_one_per_line() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &BIN, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let lines = said_lines(&command(&mut front, "help", "keys").await);
    for heading in ["Writing", "Screen", "Control", "In every menu"] {
        assert!(lines.iter().any(|l| l == heading), "no heading {heading}: {lines:?}");
    }
    for key in [
        "enter", "alt+enter", "/", "!", "\u{2191} \u{2193}", "ctrl+p", "ctrl+t", "ctrl+f", "ctrl+y", "pageup pagedown", "shift+tab",
        "ctrl+c", "alt+1 to alt+9", "type", "\u{2190} \u{2192}", "ctrl+d", "tab",
    ] {
        assert!(lines.iter().any(|l| l.starts_with(&format!("{key}  "))), "no line for {key}: {lines:?}");
    }
    assert_eq!(lines.len(), 22, "four headings and 18 keys: {lines:?}");
    assert!(lines.iter().all(|l| !l.contains("wipe-credentials")));
    finish(front, handle).await;
}

type ChildRoute = (&'static str, &'static str, (&'static str, &'static str), (&'static str, &'static str));

/// Every child of today: the pair it routes to with nothing after it and with `X` after.
const CHILD_ROUTES: [ChildRoute; 41] = [
    ("model", "main", ("model", "main"), ("model", "main X")),
    ("model", "orchestrator", ("model", "orchestrator"), ("model", "orchestrator X")),
    ("model", "implementor", ("model", "implementor"), ("model", "implementor X")),
    ("model", "worker", ("model", "worker"), ("model", "worker X")),
    ("model", "reviewer", ("model", "reviewer"), ("model", "reviewer X")),
    ("model", "utility", ("model", "utility"), ("model", "utility X")),
    ("model", "decision", ("model", "decision"), ("model", "decision X")),
    ("settings", "models", ("config", "models"), ("config", "models X")),
    ("settings", "harness", ("config", "harness"), ("config", "harness X")),
    ("settings", "output", ("config", "output"), ("config", "output X")),
    ("settings", "workflow", ("config", "workflow"), ("config", "workflow X")),
    ("settings", "cache", ("config", "cache"), ("config", "cache X")),
    ("settings", "hooks", ("config", "hooks"), ("config", "hooks X")),
    ("session", "new", ("new", ""), ("new", "X")),
    ("session", "resume", ("resume", ""), ("resume", "X")),
    ("session", "compact", ("compact", ""), ("compact", "X")),
    ("session", "handoff", ("handoff", ""), ("handoff", "X")),
    ("session", "quit", ("quit", ""), ("quit", "X")),
    ("context", "usage", ("context", ""), ("context", "X")),
    ("context", "budget", ("budget", ""), ("budget", "X")),
    ("context", "stats", ("stats", ""), ("stats", "X")),
    ("agents", "list", ("agents", ""), ("agents", "X")),
    ("agents", "orchestrator", ("orchestrator", ""), ("orchestrator", "X")),
    ("agents", "stop", ("orchestrator-kill", ""), ("orchestrator-kill", "X")),
    ("agents", "reply", ("reply", ""), ("reply", "X")),
    ("agents", "batch", ("batch", ""), ("batch", "X")),
    ("agents", "direct", ("direct", ""), ("direct", "X")),
    ("workflow", "waves", ("waves", ""), ("waves", "X")),
    ("workflow", "gate", ("gate", ""), ("gate", "X")),
    ("workflow", "git", ("git", ""), ("git", "X")),
    ("workflow", "branches", ("branches", ""), ("branches", "X")),
    ("memory", "show", ("memory", ""), ("memory", "show X")),
    ("memory", "compile", ("compile-memory", ""), ("compile-memory", "X")),
    ("memory", "sot", ("sot", ""), ("sot", "X")),
    ("skills", "browse", ("skills", "browse"), ("skills", "browse X")),
    ("skills", "hide", ("skills", "hide"), ("skills", "hide X")),
    ("skills", "show", ("skills", "show"), ("skills", "show X")),
    ("mcp", "list", ("mcp", ""), ("mcp", "X")),
    ("permissions", "mode", ("mode", ""), ("mode", "X")),
    ("permissions", "rules", ("permissions", ""), ("permissions", "X")),
    ("help", "keys", ("help", "keys"), ("help", "keys X")),
];

#[test]
fn every_child_routes_to_the_pair_its_target_reads() {
    let r = registry_of(&["config", "provider", "neverprune-true"]);
    for (primary, child, bare, with) in CHILD_ROUTES {
        let spaced = |rest: &str| format!("{child} {rest}").trim().to_string();
        assert_eq!(route(&r, primary, &spaced("")), pair(bare.0, bare.1), "/{primary} {child}");
        assert_eq!(route(&r, primary, &spaced("X")), pair(with.0, with.1), "/{primary} {child} X");
    }
    // The children the table above leaves out: the glued, the typed-decision and the add forms.
    assert_eq!(route(&r, "workflow", "neverprune true X"), pair("neverprune-true", "X"));
    assert_eq!(route(&r, "mcp", "add X"), pair("mcp", "add X"));
    assert_eq!(route(&r, "mcp", "remove X"), pair("mcp", "remove X"));
    assert_eq!(route(&r, "providers", "add X"), pair("provider", "add X"));
    assert_eq!(route(&r, "providers", "check X"), pair("provider", "check X"));
    assert_eq!(route(&r, "providers", "remove X"), pair("provider", "remove X"));
    assert_eq!(route(&r, "providers", "decisions X"), pair("providers-decisions", "X"));
    assert_eq!(route(&r, "providers", "wipe-credentials X"), pair("wipe-credentials", "X"));
    assert_eq!(route(&r, "help", "doctor X"), pair("doctor", "X"));
    // The six new children (the three modes, memory keywords, help commands and help health).
    assert_eq!(route(&r, "permissions", "manual"), pair("mode", "manual"));
    assert_eq!(route(&r, "permissions", "auto"), pair("mode", "auto"));
    assert_eq!(route(&r, "permissions", "yolo"), pair("mode", "yolo"));
    assert_eq!(route(&r, "memory", "keywords X"), pair("sot", "X"));
    assert_eq!(route(&r, "help", "commands").0, "help");
    assert_eq!(route(&r, "help", "health X"), pair("doctor", "X"));
    // Every child of the table, listed or not, is in the list above or the lines after it.
    let listed = CHILD_ROUTES.len() + 9 + 6;
    let all: usize = ALL_CHILDREN.iter().map(|(_, n)| n).sum();
    assert_eq!(listed, all, "a child was added or dropped without a route row");
}

#[tokio::test]
async fn memory_show_with_an_id_reaches_the_memory_command_as_show_id() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    for (name, args) in [("memory", "show nosuchid"), ("memory-show", "nosuchid"), ("memory:show", "nosuchid")] {
        let err = errors(&command(&mut front, name, args).await);
        assert!(err.iter().any(|m| m.contains("no memory matches")), "/{name} {args}: {err:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn a_slash_command_is_routed_once() {
    let env = Env::new();
    let (mut front, handle) = session_with(&env, &[], ScriptedProvider::new(vec![]));
    start(&mut front).await;
    // `list` is Bare, so `stop` is the word the agents command gets; it must not route again
    // to the `stop` child, which removes an orchestrator session.
    let events = command(&mut front, "agents", "list stop").await;
    let said: Vec<String> = errors(&events).into_iter().chain(findings(&events)).collect();
    assert!(said.iter().all(|m| !m.contains("orchestrator")), "{said:?}");
    // The word after a Bare child is not a second child: `/context usage budget` is `/context`.
    // The index note races the start build, so it is left out of the comparison.
    let shown = |events: Vec<Event>| {
        let kept: Vec<Event> =
            events.into_iter().filter(|e| !matches!(e, Event::StatusNote { key, .. } if key == "index")).collect();
        format!("{kept:?}")
    };
    let usage = shown(command(&mut front, "context", "").await);
    assert_eq!(shown(command(&mut front, "context", "usage budget").await), usage);
    finish(front, handle).await;
}
