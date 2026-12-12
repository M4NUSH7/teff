//! Per-agent skills: the index of an agent's own list, the restricted skill tool, the inline prompt and scoped MCP.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/skills_support.rs"]
mod skills_support;
#[path = "suite/subagents_kit.rs"]
mod kit;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::{Arc, Mutex};

use kit::{Fleet, agent_requests, configure, direct_ask, errors, open_with, spawn_call, worker_ret};
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use skills_support::write_skill;
use teff_core::session::Approvals;
use teff_core::skills::{INDEX_HEADER, InvocationLog, SKILL_TOOL, SkillTools, Skills};
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::{AgentInfo, Tool, ToolProvider};
use teff_provider::{ChatRequest, Part};
use teff_store::TeffHome;
use tools_common::{run, tool};

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// Skills `a`, `b` and `c` in a temporary home; `disabled` are off.
fn skills_of(disabled: &[&str]) -> (tempfile::TempDir, Arc<Skills>) {
    let tmp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(tmp.path().join("home"));
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    for (name, description) in [("a", "Alpha rules for the parser."), ("b", "Beta rules for the lexer."), ("c", "Gamma rules for the printer.")] {
        write_skill(&home.skills(), name, name, description, "", &format!("{}-BODY", name.to_uppercase()));
    }
    let (skills, warnings) = Skills::load(&home, &root, &names(disabled));
    assert!(warnings.is_empty(), "{warnings:?}");
    (tmp, Arc::new(skills))
}

fn line(skills: &Skills, name: &str) -> String {
    let skill = skills.get(name).unwrap_or_else(|| panic!("no enabled skill {name}"));
    format!("{}: {}", skill.name, skill.hook)
}

fn worker(skills: Option<Vec<String>>) -> AgentInfo {
    AgentInfo { role: teff_core::protocol::Role::Worker, depth: 1, writes: false, mcp: Vec::new(), skills }
}

fn skill_tools(skills: &Arc<Skills>) -> SkillTools {
    SkillTools::new(skills.clone(), Arc::new(InvocationLog::new(None)))
}

#[test]
fn index_of_lists_only_the_named_enabled_skills() {
    let (_tmp, skills) = skills_of(&["c"]);
    let text = skills.index_of(&names(&["a", "c", "zz"]));
    assert_eq!(text, format!("{INDEX_HEADER}\n{}", line(&skills, "a")));
}

#[test]
fn index_of_keeps_the_listed_order_and_header() {
    let (_tmp, skills) = skills_of(&[]);
    let text = skills.index_of(&names(&["c", "a"]));
    assert_eq!(text, format!("{INDEX_HEADER}\n{}\n{}", line(&skills, "c"), line(&skills, "a")));
    assert!(text.starts_with(INDEX_HEADER));
}

#[test]
fn an_empty_index_is_empty_text() {
    let (_tmp, skills) = skills_of(&[]);
    assert_eq!(skills.index_of(&names(&["zz"])), "");
    assert_eq!(skills.index_of(&[]), "");
}

#[tokio::test]
async fn the_skill_tool_of_a_listed_agent_refuses_an_outside_name() {
    let (_tmp, skills) = skills_of(&[]);
    let tools = skill_tools(&skills).tools(&worker(Some(names(&["a", "b"]))));
    let env = tools_common::Env::new();
    let skill = tool(&tools, SKILL_TOOL);
    let refused = run(&skill, json!({"name": "c"}), &env.cx("c1")).await;
    assert_eq!(refused.content, "skill `c` is not in this agent's skills; it may load: a, b");
    assert_ne!(refused.status, teff_core::protocol::ToolStatus::Ok);
    let loaded = run(&skill, json!({"name": "a"}), &env.cx("c2")).await;
    assert_eq!(loaded.status, teff_core::protocol::ToolStatus::Ok, "{}", loaded.content);
    assert!(loaded.content.contains("A-BODY"), "{}", loaded.content);
}

#[test]
fn an_empty_list_gives_no_skill_tool() {
    let (_tmp, skills) = skills_of(&[]);
    assert!(skill_tools(&skills).tools(&worker(Some(Vec::new()))).is_empty());
}

#[tokio::test]
async fn an_agent_without_a_list_keeps_every_skill() {
    let (_tmp, skills) = skills_of(&[]);
    let tools = skill_tools(&skills).tools(&worker(None));
    assert_eq!(tools.len(), 1);
    let env = tools_common::Env::new();
    let out = run(&tool(&tools, SKILL_TOOL), json!({"name": "c"}), &env.cx("c1")).await;
    assert_eq!(out.status, teff_core::protocol::ToolStatus::Ok, "{}", out.content);
}

/// Every `AgentInfo` the engine builds tools for.
struct Capture(Arc<Mutex<Vec<AgentInfo>>>);

impl ToolProvider for Capture {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        self.0.lock().unwrap().push(agent.clone());
        Vec::new()
    }
}

fn system_text(req: &ChatRequest) -> String {
    req.system.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

/// Runs one spawn of the agent `helper` defined by `def` over two global skills and a prompt file; returns its system text and every `AgentInfo`.
async fn spawn_helper(def: serde_json::Value) -> (String, Vec<AgentInfo>) {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let home = TeffHome::at(env.home());
    write_skill(&home.skills(), "a", "a", "Alpha rules for the parser.", "", "A-BODY");
    write_skill(&home.skills(), "b", "b", "Beta rules for the lexer.", "", "B-BODY");
    std::fs::write(env.root.join("helper.md"), "---\nrole: x\n---\nFILE-PROMPT\n").unwrap();
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![json!({"agent": "helper", "goal": "go", "context": [], "write_set": ["docs/a.md"]})]),
        text_reply(&worker_ret(&["docs/a.md"], "written")),
        text_reply("done"),
    ]);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = Arc::new(Capture(seen.clone()));
    let tweak = move |settings: &mut teff_core::config::Settings| {
        settings.workflow.agent_entries.insert("helper".into(), def);
        settings.workflow.agent_entries.insert("orchestrator".into(), json!({"may_spawn": ["helper"]}));
    };
    let opened = open_with(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, tweak, move |b| {
        b.tools(capture);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;
    let systems: Vec<String> = agent_requests(&script).iter().map(system_text).collect();
    assert_eq!(systems.len(), 1, "{systems:?}");
    let infos = seen.lock().unwrap().clone();
    (systems.into_iter().next().unwrap(), infos)
}

#[tokio::test]
async fn a_sub_agent_prompt_has_its_index_after_the_prompt() {
    let (system, infos) = spawn_helper(json!({"base": "worker", "prompt": "helper.md", "skills": ["a"]})).await;
    let at = system.find("FILE-PROMPT").expect("the agent's prompt is in its system text");
    let block = &system[at..];
    let index = block.find(INDEX_HEADER).expect("the index follows the prompt");
    let body = block.find("# skill a\nA-BODY").expect("the body of the listed skill follows");
    assert!(index < body, "{block}");
    assert!(block.contains("a: Alpha rules for the parser"), "{block}");
    assert!(!block.contains("Beta rules") && !block.contains("B-BODY"), "{block}");
    let own = infos.iter().find(|i| i.depth == 1).expect("a depth 1 agent");
    assert_eq!(own.skills, Some(names(&["a"])));
}

#[tokio::test]
async fn an_inline_prompt_wins_over_the_prompt_file() {
    let (system, _) = spawn_helper(json!({"base": "worker", "prompt": "helper.md", "prompt_text": "INLINE-PROMPT"})).await;
    assert!(system.contains("INLINE-PROMPT"), "{system}");
    assert!(!system.contains("FILE-PROMPT"), "{system}");
}

#[tokio::test]
async fn mcp_stays_scoped_to_the_agent() {
    let (_, infos) = spawn_helper(json!({"base": "worker", "prompt": "helper.md", "mcp": ["docs"]})).await;
    let own = infos.iter().find(|i| i.depth == 1).expect("a depth 1 agent");
    assert_eq!(own.mcp, names(&["docs"]));
    assert_eq!(own.skills, None, "a def with no skills key has no list");
    assert!(infos.iter().filter(|i| i.depth == 0).all(|i| i.mcp.is_empty()), "{infos:?}");
}
