//! Every refusal of the MCP tools, the sub-agent manager, the spawn tool and the mailbox defaults ends with `; next: <the allowed step>`.

#[path = "suite/config_common/mod.rs"]
mod config_common;
#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/mcp_common/mod.rs"]
mod mcp_common;
#[path = "suite/subagents_kit.rs"]
mod kit;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use teff_core::agents::{Access, Network};
use teff_core::config::TeffHome;
use teff_core::mailbox::DENY_DEFAULT;
use teff_core::mcp::{McpHub, McpTools};
use teff_core::message_tool::OVERRIDE_DEFAULT;
use teff_core::protocol::{FrontEnd, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::subagents::{Manager, SpawnCx, SpawnRequest, SpawnTools, SubRole};
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::{Tool, ToolProvider};
use tools_common::{invalid, refusal, session_agent};

const DEPTH_ONE: &str = "agents run at depth 1: an agent never starts another agent; return your findings to the lead instead";

/// `(name, the whole text, the reason it had before the step was added)`.
type Case = (&'static str, String, String);

fn split(name: &str, full: &str) -> (String, String) {
    let (reason, step) = full.split_once("; next: ").unwrap_or_else(|| panic!("{name}: no `; next: ` in {full:?}"));
    (reason.to_string(), step.to_string())
}

fn assert_steps(cases: &[Case], steps: &[&str]) {
    assert_eq!(cases.len(), steps.len());
    for ((name, full, _), wanted) in cases.iter().zip(steps) {
        let (_, step) = split(name, full);
        assert!(!step.is_empty() && !step.contains('\n') && step.chars().count() <= 160, "{name}: {full:?}");
        assert_eq!(&step, wanted, "{name}");
    }
}

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn access(network: Network) -> Arc<Access> {
    Arc::new(Access { tools: list(&["*"]), read: list(&["**"]), write: list(&["**"]), exec: list(&["*"]), network, mcp: Vec::new() })
}

// ---------------------------------------------------------------------------------------
// MCP

fn mcp_hub() -> (mcp_common::Env, Arc<McpHub>) {
    let env = mcp_common::Env::new();
    env.write_global(
        "[mcp.servers.fake]\nenabled = true\ncommand = 'true'\n[mcp.servers.other]\nenabled = true\ncommand = 'true'\n[mcp.servers.off]\nenabled = false\ncommand = 'true'\n[mcp.servers.web]\nenabled = true\nurl = 'https://example.com/mcp'\n",
    );
    std::fs::write(TeffHome::at(env.home()).workflow_json(), r#"{"mcp": {"reviewer": ["other"]}}"#).unwrap();
    let hub = env.hub();
    (env, hub)
}

fn mcp_call(hub: &Arc<McpHub>, info: &teff_core::tool::AgentInfo) -> Arc<dyn Tool> {
    McpTools::new(hub.clone()).tools(info).into_iter().find(|t| t.def().name == "mcp_call").expect("the role sees a server")
}

fn mcp_cases() -> Vec<Case> {
    let (_env, hub) = mcp_hub();
    let tools = tools_common::Env::new();
    let reviewer = tools_common::subagent(teff_core::protocol::Role::Reviewer, false);
    let asked = |server: &str| json!({"server": server, "tool": "search"});
    let with_network = |network: Network| {
        let mut cx = tools.cx("c1");
        cx.access = Some(access(network));
        cx
    };
    let lead = mcp_call(&hub, &session_agent());
    vec![
        (
            "not_available",
            refusal(mcp_call(&hub, &reviewer).actions(&asked("fake"), &tools.cx("c1")).unwrap_err()),
            "mcp server fake is not available to this role".to_string(),
        ),
        ("no_server", invalid(lead.actions(&asked("ghost"), &tools.cx("c1")).unwrap_err()), "no mcp server named ghost".to_string()),
        (
            "network_off",
            refusal(lead.actions(&asked("fake"), &with_network(Network::Off)).unwrap_err()),
            "network is off for this agent: mcp server fake".to_string(),
        ),
        (
            "host_not_listed",
            refusal(lead.actions(&asked("web"), &with_network(Network::Hosts(list(&["other.example"])))).unwrap_err()),
            "network: example.com is not in this agent's hosts (mcp server web)".to_string(),
        ),
        ("disabled", refusal(lead.actions(&asked("off"), &tools.cx("c1")).unwrap_err()), "server off disabled".to_string()),
    ]
}

const MCP_STEPS: [&str; 5] = [
    "ask the lead to call it",
    "list the servers with mcp_schema",
    "ask the user to allow network for this agent",
    "use a listed host or ask the user to add it",
    "ask the user to enable it with /mcp",
];

#[tokio::test(flavor = "multi_thread")]
async fn every_mcp_refusal_names_a_next_step() {
    assert_steps(&mcp_cases(), &MCP_STEPS);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_tool_listing_text_is_unchanged() {
    let env = mcp_common::Env::new();
    env.write_global(&mcp_common::stdio_server("fake", true, &[]));
    let hub = env.hub();
    hub.connect_enabled().await;
    let schema = McpTools::new(hub.clone()).tools(&session_agent()).into_iter().find(|t| t.def().name == "mcp_schema").expect("the schema tool");
    let tools = tools_common::Env::new();
    let out = tools_common::run(&schema, json!({"server": "fake", "tool": "nope"}), &tools.cx("c1")).await;
    assert_eq!(out.content, "fake has no tool nope; its tools: search, wipe, structured, image, big, fail, env");
}

// ---------------------------------------------------------------------------------------
// The manager

struct Lead {
    _env: loop_common::Env,
    front: FrontEnd,
    handle: SessionHandle,
    manager: Arc<Manager>,
    session: SessionId,
}

fn write_agent(home: &Path, name: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(name), text).unwrap();
}

/// A session after one turn that ran an explore agent, so the engine is bound and an agent session exists.
async fn lead() -> Lead {
    let env = loop_common::Env::new();
    kit::configure(&env.home(), "manual", "", None);
    write_agent(&env.home(), "explore.finder.toml", "description = \"Finds things\"\n");
    write_agent(&env.home(), "orchestrator.boss.toml", "description = \"A lead\"\n");
    let script =
        ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("explore", "look")]), text_reply(&kit::explore_ret("found")), text_reply("done")]);
    let slot: Arc<Mutex<Option<Arc<Manager>>>> = Arc::default();
    let into = slot.clone();
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, move |b| {
        *into.lock().unwrap() = b.get::<Manager>();
    });
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = loop_common::started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "explore").await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");
    let manager = slot.lock().unwrap().clone().expect("the manager is installed");
    Lead { _env: env, front, handle, manager, session }
}

fn request(role: SubRole, agent: Option<&str>) -> SpawnRequest {
    SpawnRequest { role, task: None, goal: "look".into(), context: Vec::new(), write_set: Vec::new(), checks: Vec::new(), commands: Vec::new(), agent: agent.map(str::to_string) }
}

/// The summary of the refusal a spawn gets.
async fn refused(lead: &Lead, cx: &SpawnCx, req: SpawnRequest) -> String {
    let result = lead.manager.submit(cx.clone(), req).result().await;
    assert!(!result.ok, "{result:?}");
    result.summary
}

/// The four manager refusals; the shutdown one comes last because it stops the manager.
async fn manager_cases(lead: &Lead) -> Vec<Case> {
    let cx = lead.manager.cx_of_session(&lead.session).expect("a turn bound the engine");
    let unknown = refused(lead, &cx, request(SubRole::Explore, Some("ghost"))).await;
    let base = refused(lead, &cx, request(SubRole::Explore, Some("boss"))).await;
    let mismatch = refused(lead, &cx, request(SubRole::Worker, Some("finder"))).await;
    lead.manager.stop_all().await;
    let stopping = refused(lead, &cx, request(SubRole::Explore, None)).await;
    vec![
        ("shutting_down", stopping, "the engine is shutting down".to_string()),
        ("unknown_agent", unknown, "unknown agent `ghost`".to_string()),
        ("bad_base", base, "agent `boss` has base orchestrator and cannot be spawned".to_string()),
        ("role_mismatch", mismatch, "agent `finder` is a explore, the request says worker".to_string()),
    ]
}

const MANAGER_STEPS: [&str; 4] = [
    "wait for the session to end",
    "list agents with /agents",
    "pick an agent whose base is explore, worker, implementor, reviewer or utility",
    "set role to explore or drop the role",
];

#[tokio::test]
async fn every_manager_refusal_names_a_next_step() {
    let lead = lead().await;
    assert_steps(&manager_cases(&lead).await, &MANAGER_STEPS);
    loop_common::finish(lead.front, lead.handle).await;
}

#[tokio::test]
async fn the_depth_one_refusal_is_not_doubled() {
    let lead = lead().await;
    let agent_session = lead.manager.snapshot().first().expect("the explore agent ran").session.clone();
    let cx = lead.manager.cx_of_session(&agent_session).expect("the engine is bound");
    let result = lead.manager.submit(cx, request(SubRole::Explore, None)).result().await;
    assert!(!result.ok, "{result:?}");
    assert_eq!(result.summary, DEPTH_ONE, "the 45-05 wording already names the step");
    assert!(result.summary.matches("next:").count() <= 1, "{}", result.summary);
    loop_common::finish(lead.front, lead.handle).await;
}

// ---------------------------------------------------------------------------------------
// The spawn tool

fn spawn_input(entry: Value) -> Value {
    json!({"agents": [entry]})
}

fn spawn_refusal(env: &tools_common::Env, input: Value) -> String {
    let tool = SpawnTools::new(Manager::new(1)).with_settings(&env.settings).tools(&session_agent()).pop().expect("the orchestrator has spawn");
    invalid(tool.actions(&input, &env.cx("c1")).unwrap_err())
}

fn spawn_cases() -> Vec<Case> {
    let restricted = config_common::Env::new();
    restricted.write_home("agents/orchestrator.orchestrator.toml", "may_spawn = [\"worker\"]\n");
    restricted.write_home("agents/worker.docs-writer.toml", "description = \"Writes docs\"\n");
    let restricted = tools_common::Env::with_settings(restricted.load().0);
    let open = config_common::Env::new();
    open.write_home("agents/worker.docs-writer.toml", "description = \"Writes docs\"\n");
    let open = tools_common::Env::with_settings(open.load().0);

    vec![
        (
            "may_spawn",
            spawn_refusal(&restricted, spawn_input(json!({"agent": "docs-writer", "goal": "x", "context": []}))),
            "agents[0]: `docs-writer` is not in may_spawn of the orchestrator (worker)".to_string(),
        ),
        (
            "role_mismatch",
            spawn_refusal(&open, spawn_input(json!({"agent": "docs-writer", "role": "implementor", "goal": "x", "context": []}))),
            "agents[0]: `role` says implementor but agent `docs-writer` is a worker".to_string(),
        ),
        ("entry_count", spawn_refusal(&open, json!({"agents": []})), "`agents` takes 1 to 6 entries, got 0".to_string()),
        (
            "not_an_array",
            spawn_refusal(&open, spawn_input(json!({"role": "explore", "goal": "x", "context": [1]}))),
            "agents[0]: `context` must be an array of strings".to_string(),
        ),
    ]
}

const SPAWN_STEPS: [&str; 4] = ["spawn one of worker", "set role to worker", "send between 1 and 6 entries", "pass a JSON array of strings"];

#[test]
fn the_spawn_tool_refusals_name_a_next_step() {
    assert_steps(&spawn_cases(), &SPAWN_STEPS);
}

// ---------------------------------------------------------------------------------------
// The mailbox defaults

fn mailbox_cases() -> Vec<Case> {
    vec![
        ("deny_default", DENY_DEFAULT.to_string(), "no answer in time; denied".to_string()),
        ("override_default", OVERRIDE_DEFAULT.to_string(), "no override given; do not attempt the action".to_string()),
    ]
}

#[test]
fn the_mailbox_defaults_name_a_next_step() {
    assert_eq!(DENY_DEFAULT, "no answer in time; denied; next: ask again with a shorter question or stop");
    assert_eq!(OVERRIDE_DEFAULT, "no override given; do not attempt the action; next: continue with another step or stop");
    assert_steps(&mailbox_cases(), &["ask again with a shorter question or stop", "continue with another step or stop"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_reason_before_next_is_unchanged() {
    let lead = lead().await;
    let mut all = mcp_cases();
    all.extend(manager_cases(&lead).await);
    all.extend(spawn_cases());
    all.extend(mailbox_cases());
    assert_eq!(all.len(), 15);
    for (name, full, former) in all {
        let (reason, _) = split(name, &full);
        assert_eq!(reason, former, "{name}");
    }
    loop_common::finish(lead.front, lead.handle).await;
}
