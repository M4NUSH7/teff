//! The spawn line (agents with their descriptions, user-only agents, depth one) and the single write lease.

#[path = "suite/config_common/mod.rs"]
mod config_common;
#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::config::Settings;
use teff_core::protocol::{AgentId, SessionId, ToolStatus};
use teff_core::session::Approvals;
use teff_core::subagents::{Leases, Manager, SpawnRequest, SpawnTools, SubRole};
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::{Tool, ToolProvider, WriteSet};
use tools_common::session_agent;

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

fn spawn_tool(settings: &Settings) -> Arc<dyn Tool> {
    SpawnTools::new(Manager::new(1)).with_settings(settings).tools(&session_agent()).pop().expect("the orchestrator has spawn")
}

fn agent_enum(tool: &Arc<dyn Tool>) -> Vec<String> {
    let schema = &tool.def().schema["properties"]["agents"]["items"]["properties"]["agent"]["enum"];
    schema.as_array().map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

fn ws(entries: &[&str]) -> WriteSet {
    WriteSet { entries: entries.iter().map(|e| (*e).to_string()).collect() }
}

fn id(name: &str) -> AgentId {
    AgentId(name.into())
}

const DEPTH_ONE: &str = "agents run at depth 1: an agent never starts another agent; return your findings to the lead instead";

#[test]
fn the_spawn_tool_lists_file_agents_with_descriptions() {
    let long = "x".repeat(150);
    let settings = settings_with(&[
        ("explore.finder.toml", "description = \"Finds code by shape\"\n"),
        ("worker.fixer.toml", "description = \"Fixes small bugs\"\n"),
        ("worker.longwinded.toml", &format!("description = \"{long}\"\n")),
    ]);
    let tool = spawn_tool(&settings);
    let text = tool.def().description.clone();
    assert!(text.contains("Agents you may start: "), "{text}");
    assert_eq!(text.matches("finder (Finds code by shape)").count(), 1, "{text}");
    assert_eq!(text.matches("fixer (Fixes small bugs)").count(), 1, "{text}");
    assert!(text.find("finder (").unwrap() < text.find("fixer (").unwrap(), "name order: {text}");
    let start = text.find("longwinded").unwrap_or_else(|| panic!("longwinded is not listed: {text}"));
    let entry = text[start..].split("; ").next().unwrap().trim_end_matches('.');
    assert!(entry.chars().count() <= 100, "{} characters: {entry}", entry.chars().count());
    let names = agent_enum(&tool);
    assert!(names.iter().any(|n| n == "finder") && names.iter().any(|n| n == "fixer"), "{names:?}");
}

#[test]
fn a_non_spawnable_agent_is_not_listed() {
    let settings = settings_with(&[
        ("explore.finder.toml", "description = \"Finds code by shape\"\n"),
        ("explore.hidden.toml", "description = \"Hidden helper\"\nspawnable = false\n"),
    ]);
    let tool = spawn_tool(&settings);
    let text = tool.def().description.clone();
    assert!(text.contains("finder (Finds code by shape)"), "a file agent is listed: {text}");
    assert!(!text.contains("hidden") && !text.contains("Hidden helper"), "{text}");
    let names = agent_enum(&tool);
    assert!(names.iter().any(|n| n == "finder"), "{names:?}");
    assert!(!names.iter().any(|n| n == "hidden"), "{names:?}");
}

#[tokio::test]
async fn naming_a_user_only_agent_says_how_the_user_starts_it() {
    let settings = settings_with(&[
        ("explore.quiet.toml", "spawnable = false\nslash = true\n"),
        ("explore.loud.toml", "spawnable = false\nslash = false\n"),
    ]);
    let env = tools_common::Env::with_settings(settings);
    let tool = spawn_tool(&env.settings);
    let call = |name: &str| json!({"agents": [{"agent": name, "goal": "look", "context": []}]});

    let quiet = tools_common::run(&tool, call("quiet"), &env.cx("c1")).await;
    assert_eq!(quiet.status, ToolStatus::Failed, "{quiet:?}");
    assert!(quiet.content.contains("agent `quiet` is user-only; the user starts it with /quiet"), "{}", quiet.content);

    let loud = tools_common::run(&tool, call("loud"), &env.cx("c2")).await;
    assert_eq!(loud.status, ToolStatus::Failed, "{loud:?}");
    assert!(
        loud.content.contains("agent `loud` is user-only and has no slash command; ask the user to enable slash in its file"),
        "{}",
        loud.content
    );
}

#[tokio::test]
async fn a_depth_one_agent_cannot_spawn() {
    let env = loop_common::Env::new();
    kit::configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        kit::spawn_call("s1", vec![kit::agent("explore", "look")]),
        text_reply(&kit::explore_ret("found")),
        text_reply("done"),
    ]);
    let slot = Slot::default();
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "explore").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");

    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    let agent_session = manager.snapshot().first().expect("the explore agent ran").session.clone();
    let cx = manager.cx_of_session(&agent_session).expect("the engine is bound after a turn");
    let request = SpawnRequest { role: SubRole::Explore, task: None, goal: "look again".into(), context: Vec::new(), write_set: Vec::new(), checks: Vec::new(), commands: Vec::new(), agent: None };
    let refused = manager.submit(cx, request).result().await;
    assert!(!refused.ok, "{refused:?}");
    assert_eq!(refused.summary, DEPTH_ONE);
    loop_common::finish(front, handle).await;
}

#[tokio::test]
async fn cx_of_session_is_none_before_binding_and_some_after() {
    assert!(Manager::new(1).cx_of_session(&SessionId("s0".into())).is_none(), "a manager no engine has bound");

    let env = loop_common::Env::new();
    kit::configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![text_reply("done")]);
    let slot = Slot::default();
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, grab(&slot));
    let (mut front, handle) = (o.front, o.handle);
    loop_common::started(&mut front).await;
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    let session = SessionId("s0".into());
    assert!(manager.cx_of_session(&session).is_none(), "no turn has bound the turn IO yet");
    loop_common::run_turn(&mut front, "go").await;
    assert!(manager.cx_of_session(&session).is_some(), "a turn bound the engine");
    loop_common::finish(front, handle).await;
}

#[test]
fn single_writer_blocks_a_disjoint_second_writer() {
    let leases = Leases::single_writer();
    assert!(leases.try_acquire(&id("worker-1"), &ws(&["a/"])));
    assert!(!leases.try_acquire(&id("worker-2"), &ws(&["b/"])), "a disjoint set still waits for the one writer");
    leases.release(&id("worker-1"));
    assert!(leases.try_acquire(&id("worker-2"), &ws(&["b/"])), "the lease is free after the release");
}

#[test]
fn single_writer_allows_a_read_only_agent() {
    let leases = Leases::single_writer();
    assert!(leases.try_acquire(&id("worker-1"), &ws(&["a/"])));
    assert!(leases.try_acquire(&id("explore-1"), &ws(&[])), "an empty write set never waits");
    assert!(!leases.try_acquire(&id("worker-2"), &ws(&["b/"])));
}

#[test]
fn the_overlap_rule_is_unchanged_for_new() {
    let leases = Leases::new();
    assert!(leases.try_acquire(&id("worker-1"), &ws(&["a/"])));
    assert!(leases.try_acquire(&id("worker-2"), &ws(&["b/"])), "disjoint sets run together");
    assert!(!leases.try_acquire(&id("worker-3"), &ws(&["a/x.rs"])), "an overlapping set waits");
}

#[tokio::test]
async fn release_wakes_the_waiting_writer() {
    let leases = Arc::new(Leases::single_writer());
    assert!(leases.try_acquire(&id("worker-1"), &ws(&["a/"])));
    let waiting = {
        let leases = leases.clone();
        tokio::spawn(async move { leases.acquire(&id("worker-2"), &ws(&["b/"])).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "the second writer waits while the lease is held");
    leases.release(&id("worker-1"));
    tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("release wakes the waiting writer").unwrap();
}
