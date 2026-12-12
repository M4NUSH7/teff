//! `/name task` starts the agent `name` at depth 1 for every agent file that sets `slash = true`.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/config_common/mod.rs"]
mod config_common;
#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_core::commands::{CommandSpec, Registry};
use teff_core::config::Settings;
use teff_core::protocol::CommandKind;
use teff_core::session::Approvals;
use teff_core::subagents::{Manager, slash};
use teff_core::testing::{ScriptedProvider, text_reply};

type Slot = Arc<Mutex<Option<Arc<Manager>>>>;

fn grab(slot: &Slot) -> impl FnOnce(&mut teff_core::engine::EngineBuilder) + Send + 'static {
    let slot = slot.clone();
    move |b| *slot.lock().unwrap() = b.get::<Manager>()
}

/// The settings of a global folder holding these agent files, `(file name, text)`.
fn settings_with(files: &[(&str, &str)]) -> Settings {
    let env = config_common::Env::new();
    for (name, text) in files {
        env.write_home(&format!("agents/{name}"), text);
    }
    env.load().0
}

fn write_agent(home: &Path, name: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

fn row(registry: &Registry, name: &str) -> Option<CommandSpec> {
    registry.specs().into_iter().find(|s| s.name == name)
}

#[test]
fn a_slash_agent_registers_as_an_agent_row() {
    let long = "x".repeat(90);
    let settings = settings_with(&[("explore.finder.toml", &format!("description = \"{long}\"\nslash = true\n"))]);
    let registry = Registry::new();
    let warnings = slash::register(&registry, &settings, &Manager::new(1));
    let finder = row(&registry, "finder").unwrap_or_else(|| panic!("no row for finder; warnings: {warnings:?}"));
    assert_eq!(finder.kind, CommandKind::Agent);
    assert!(finder.summary.chars().count() <= 60, "{}", finder.summary);
    assert!(!finder.summary.is_empty());
    assert_eq!(finder.usage, "/finder <task>");
}

#[test]
fn an_agent_without_slash_has_no_row() {
    let settings = settings_with(&[
        ("explore.quiet.toml", "description = \"Stays out of the list\"\nslash = false\n"),
        ("explore.plain.toml", "description = \"Sets nothing about slash\"\n"),
        ("explore.loud.toml", "description = \"Has a row\"\nslash = true\n"),
    ]);
    let registry = Registry::new();
    slash::register(&registry, &settings, &Manager::new(1));
    assert!(row(&registry, "loud").is_some(), "the control agent with slash = true has a row");
    assert!(row(&registry, "quiet").is_none() && row(&registry, "plain").is_none(), "{:?}", registry.specs());
}

#[test]
fn an_orchestrator_base_with_slash_is_skipped_with_a_warning() {
    let settings = settings_with(&[("orchestrator.boss.toml", "description = \"A lead\"\nslash = true\n"), ("explore.loud.toml", "slash = true\n")]);
    let registry = Registry::new();
    let warnings = slash::register(&registry, &settings, &Manager::new(1));
    assert!(row(&registry, "loud").is_some(), "the control agent has a row");
    assert!(row(&registry, "boss").is_none(), "{:?}", registry.specs());
    assert!(warnings.iter().any(|w| w == "boss: slash needs a base that can run as a sub-agent"), "{warnings:?}");
}

#[test]
fn a_utility_agent_with_slash_registers() {
    let settings = settings_with(&[("utility.writer.toml", "description = \"Writes a short note\"\nslash = true\n")]);
    let registry = Registry::new();
    slash::register(&registry, &settings, &Manager::new(1));
    let writer = row(&registry, "writer").expect("the utility agent has a row");
    assert_eq!(writer.kind, CommandKind::Agent);
}

#[test]
fn a_name_that_is_a_command_is_not_registered() {
    let settings = settings_with(&[("explore.finder.toml", "slash = true\n")]);
    let registry = Registry::new();
    registry.register_spec(CommandSpec::new("finder", "A command that came first", "/finder"));
    let warnings = slash::register(&registry, &settings, &Manager::new(1));
    let kept = row(&registry, "finder").expect("the command stays");
    assert_eq!((kept.kind, kept.summary.as_str()), (CommandKind::Command, "A command that came first"));
    assert!(warnings.iter().any(|w| w == "finder: a command of that name exists; rename the agent file"), "{warnings:?}");
}

/// A session whose global folder holds `finder` with `slash = true` and a plain-text return.
struct Rig {
    env: loop_common::Env,
}

impl Rig {
    fn new() -> Self {
        let env = loop_common::Env::new();
        kit::configure(&env.home(), "manual", "", None);
        write_agent(&env.home(), "explore.finder.toml", "description = \"Finds code by shape\"\nslash = true\nreturns = \"text\"\n");
        Rig { env }
    }
}

async fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..400 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn an_empty_task_starts_nothing() {
    let rig = Rig::new();
    let script = ScriptedProvider::new(vec![text_reply("hello")]);
    let slot = Slot::default();
    let o = kit::open(&rig.env.home(), &rig.env.root, kit::Fleet::single(script.clone()), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "hi").await;

    let events = commands_common::command(&mut front, "finder", "").await;
    let errors = commands_common::errors(&events);
    assert!(errors.iter().any(|e| e == "usage: /finder <task>"), "{errors:?}");
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    assert!(manager.snapshot().is_empty(), "no agent started: {:?}", manager.snapshot());
    assert!(kit::agent_requests(&script).is_empty());
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn a_task_starts_the_named_agent_at_depth_one() {
    let rig = Rig::new();
    let script = ScriptedProvider::new(vec![text_reply("hello"), text_reply("the parser is in a.rs")]);
    let slot = Slot::default();
    let o = kit::open(&rig.env.home(), &rig.env.root, kit::Fleet::single(script.clone()), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "hi").await;

    let events = commands_common::command(&mut front, "finder", "find the parser").await;
    assert!(commands_common::errors(&events).is_empty(), "{events:?}");
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    wait_for("the agent row", || !manager.snapshot().is_empty()).await;
    let rows = manager.snapshot();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].agent.0.starts_with("finder-"), "{:?}", rows[0].agent);

    wait_for("the agent request", || !kit::agent_requests(&script).is_empty()).await;
    let request = &kit::agent_requests(&script)[0];
    assert!(kit::request_text(request).contains("scope: find the parser"), "the goal is the task");
    assert!(!kit::has_tool(request, "spawn"), "an agent at depth 1 has no spawn tool");
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn the_result_reaches_the_inbox() {
    let rig = Rig::new();
    let script = ScriptedProvider::new(vec![text_reply("hello"), text_reply("the parser is in a.rs")]);
    let slot = Slot::default();
    let o = kit::open(&rig.env.home(), &rig.env.root, kit::Fleet::single(script.clone()), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "hi").await;

    commands_common::command(&mut front, "finder", "find the parser").await;
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    let mut found = Vec::new();
    for _ in 0..400 {
        found.extend(manager.take_unclaimed());
        if !found.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].agent.0.starts_with("finder-"), "{:?}", found[0].agent);
    assert!(found[0].summary.contains("the parser is in a.rs") || found[0].ret.is_some(), "{:?}", found[0]);
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn not_ready_manager_complains() {
    let rig = Rig::new();
    let script = ScriptedProvider::new(vec![text_reply("hello")]);
    let slot = Slot::default();
    let o = kit::open(&rig.env.home(), &rig.env.root, kit::Fleet::single(script.clone()), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;

    let events = commands_common::command(&mut front, "finder", "find the parser").await;
    let errors = commands_common::errors(&events);
    assert!(errors.iter().any(|e| e == "agents are not ready yet; try again after the first prompt"), "{errors:?}");
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    assert!(manager.snapshot().is_empty());
    loop_common::finish(front, handle).await;
}
