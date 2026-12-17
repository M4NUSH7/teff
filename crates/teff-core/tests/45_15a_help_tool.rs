//! The `help` tool: topics and one-item references generated from the key registry, the hook events, the agent file keys and the primary commands.

#[path = "suite/config_common/mod.rs"]
mod config_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::agents::files::AGENT_FILE_KEYS;
use teff_core::config::rules::ValueKind;
use teff_core::config::schema::{Key, Registry, Strict};
use teff_core::help_tool::{HelpTools, answer, topics};
use teff_core::hooks::HookKind;
use teff_core::protocol::{Role, ToolStatus};
use teff_core::tokens;
use teff_core::tool::{AgentInfo, Tool, ToolProvider};

const FOOTER: &str = "call help(\"<topic>\") for one item";
const PRIMARIES: [&str; 17] = [
    "new", "resume", "rename", "model", "settings", "compact", "providers", "agents", "context", "permissions", "memory", "skills", "mcp",
    "workflow", "handoff", "help", "quit",
];

fn help_tool() -> Arc<dyn Tool> {
    let tools = HelpTools::new().tools(&tools_common::session_agent());
    assert_eq!(tools.len(), 1, "the orchestrator at depth 0 gets one tool");
    assert_eq!(tools[0].def().name, "help");
    tools.into_iter().next().unwrap()
}

/// What `help(topic)` returns through the tool, with its status.
async fn call(input: Value) -> (ToolStatus, String) {
    let env = tools_common::Env::new();
    let out = tools_common::run(&help_tool(), input, &env.cx("c1")).await;
    (out.status, out.content)
}

async fn ok_text(input: Value) -> String {
    let (status, text) = call(input).await;
    assert_ne!(status, ToolStatus::Failed, "{text}");
    text
}

fn demo(path: &'static str, doc: &'static str, help: &str, why: &str, example: &str) -> Key {
    Key { doc, help: help.into(), why: why.into(), example: example.into(), ..config_common::row(path, ValueKind::Bool, Strict::None) }
}

/// The shared registry plus `extra` rows.
fn with_rows(extra: Vec<Key>) -> Registry {
    let mut rows = Registry::shared().all().to_vec();
    rows.extend(extra);
    Registry::from_keys(rows)
}

#[test]
fn the_description_is_one_sentence_within_forty_tokens() {
    let tool = help_tool();
    let def = tool.def();
    assert_eq!(def.description, "Look up how teff works: help() lists topics; help(\"workflow.stage\") shows one.");
    assert!(tokens::count(&def.description) <= 40, "{} tokens", tokens::count(&def.description));
    assert!(def.read_only, "help reads and writes nothing");
    assert_eq!(def.schema["properties"]["topic"]["type"], "string");
    assert!(def.schema["required"].as_array().is_none_or(|r| r.is_empty()), "the topic is optional: {}", def.schema);
}

#[tokio::test]
async fn help_lists_topics_and_the_footer() {
    let text = ok_text(json!({})).await;
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() <= 120, "{} lines", lines.len());
    for wanted in ["workflow.", "hook.checkpoint", "agent.returns", "command"] {
        assert!(text.contains(wanted), "{wanted} is missing:\n{text}");
    }
    assert_eq!(lines.last().copied(), Some(FOOTER), "the footer closes the list");
    assert!(lines.iter().any(|l| l.starts_with("workflow.stage") && l.contains("keys)")), "a table line with its count:\n{text}");
    assert!(lines.iter().any(|l| l.starts_with("hooks") && l.contains("keys)")), "{text}");
    assert_eq!(lines.iter().filter(|l| l.starts_with("hook.")).count(), HookKind::ALL.len(), "one line per event");
    assert_eq!(lines.iter().filter(|l| l.starts_with("agent.")).count(), AGENT_FILE_KEYS.len(), "one line per agent key");
    assert!(lines.iter().any(|l| l.starts_with("command") && l.contains("slash commands")), "{text}");
    assert_eq!(text.trim_end(), topics(Registry::shared()).trim_end(), "the tool answers help() with `topics`");
}

#[tokio::test]
async fn a_workflow_topic_prints_rows_from_the_registry() {
    let text = ok_text(json!({"topic": "workflow.stage"})).await;
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let registry = Registry::shared();
    let at = lines.iter().position(|l| *l == "workflow.stage.max_rounds").unwrap_or_else(|| panic!("no block for max_rounds:\n{text}"));
    let key = registry.get("workflow.stage.max_rounds").unwrap();
    let expected_type = format!("type {} {}", key.kind.0.type_name(), key.range_text().unwrap_or_default());
    assert_eq!(lines[at + 1], expected_type.trim_end());
    assert_eq!(lines[at + 2], format!("default {}", key.default_text()));
    assert_eq!(lines[at + 3], key.doc);

    let after = registry.get("workflow.stage.after").unwrap();
    let at = lines.iter().position(|l| *l == "workflow.stage.after").unwrap_or_else(|| panic!("no block for after:\n{text}"));
    assert!(lines[at + 1].starts_with(&format!("type {}", after.kind.0.type_name())), "{}", lines[at + 1]);
    let stage_keys = registry.all().iter().filter(|k| k.path.starts_with("workflow.stage.")).count();
    assert_eq!(lines.iter().filter(|l| l.starts_with("workflow.stage.")).count(), stage_keys, "one block per stage key");
    assert!(!text.contains("workflow.review."), "only the one table");
}

#[tokio::test]
async fn a_single_key_topic_prints_one_row() {
    let text = ok_text(json!({"topic": "workflow.stage.max_rounds"})).await;
    assert_eq!(text.lines().filter(|l| l.trim().starts_with("workflow.")).count(), 1, "{text}");
    assert!(text.contains("default 3"), "{text}");
    assert!(!text.contains("workflow.stage.after"), "{text}");

    let registry = with_rows(vec![
        demo("workflow.zzdemo.full", "A demo flag", "demo help text", "demo why text", "zzdemo.full = true"),
        demo("workflow.zzdemo.bare", "A bare demo flag", "", "", ""),
    ]);
    let full = answer(&registry, "workflow.zzdemo.full").unwrap();
    for line in ["help: demo help text", "why: demo why text", "example: zzdemo.full = true"] {
        assert!(full.lines().any(|l| l.trim() == line), "{line} is missing:\n{full}");
    }
    let bare = answer(&registry, "workflow.zzdemo.bare").unwrap();
    assert!(!bare.lines().any(|l| ["help:", "why:", "example:"].iter().any(|p| l.trim().starts_with(p))), "an empty field prints no line:\n{bare}");
}

#[tokio::test]
async fn a_hook_topic_prints_the_doc_and_the_boundary_note() {
    for kind in HookKind::ALL {
        let text = ok_text(json!({"topic": format!("hook.{}", kind.as_str())})).await;
        assert!(text.contains(kind.doc()), "{}: the doc is missing:\n{text}", kind.as_str());
        let set = format!("set it with [[hooks]] event = \"{}\" in config.toml", kind.as_str());
        assert!(text.lines().any(|l| l.trim() == set), "{}: no `{set}` line:\n{text}", kind.as_str());
        assert_eq!(text.contains("agent = \"name\""), kind.is_boundary(), "{}: the agent note follows the boundary rule:\n{text}", kind.as_str());
    }
    assert!(ok_text(json!({"topic": "hook.checkpoint"})).await.contains("an agent hook is allowed: agent = \"name\""));
}

#[tokio::test]
async fn an_agent_key_topic_prints_the_doc() {
    let (_, doc) = AGENT_FILE_KEYS.iter().find(|(key, _)| *key == "returns").expect("returns is an agent key");
    let text = ok_text(json!({"topic": "agent.returns"})).await;
    assert!(text.contains("returns") && text.contains(doc), "{text}");
    assert!(text.lines().any(|l| l.trim() == "file: .teff/agents/{prefix}.{name}.toml"), "{text}");

    let all = ok_text(json!({"topic": "agent"})).await;
    for (key, _) in AGENT_FILE_KEYS {
        assert!(all.lines().any(|l| l.trim_start().starts_with(key) || l.contains(&format!("agent.{key}"))), "{key} has no line:\n{all}");
    }
}

#[tokio::test]
async fn command_lists_the_sixteen_commands() {
    let text = ok_text(json!({"topic": "command"})).await;
    for name in PRIMARIES {
        assert!(text.lines().any(|l| l.trim_start().starts_with(name)), "/{name} has no line:\n{text}");
    }
    assert!(text.lines().any(|l| l.contains("Choose the models")), "the summary comes from the primaries table:\n{text}");
    assert!(text.lines().count() >= 16 && text.lines().count() <= 18, "{text}");
}

#[test]
fn a_long_answer_is_cut_with_a_pointer() {
    let rows: Vec<Key> = (0..80)
        .map(|i| {
            let path: &'static str = Box::leak(format!("workflow.big.k{i:02}").into_boxed_str());
            demo(path, "A key with a documentation line that takes a few tokens to say", "help text that also takes a few tokens", "why text that explains the key", "big.k = true")
        })
        .collect();
    let registry = Registry::from_keys(rows);
    let text = answer(&registry, "workflow.big").unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    let pointer = lines.pop().unwrap();
    assert_eq!(pointer, "... more: help(\"workflow.big.<sub>\")");
    assert!(tokens::count(&lines.join("\n")) <= 600, "{} tokens before the pointer", tokens::count(&lines.join("\n")));
    assert!(lines.len() > 10, "the answer keeps whole lines up to the cap");

    let short = answer(&registry, "workflow.big.k03").unwrap();
    assert!(!short.contains("... more:"), "a short answer has no pointer:\n{short}");
}

#[tokio::test]
async fn an_unknown_topic_fails_with_neighbours() {
    let (status, text) = call(json!({"topic": "workflow.stag"})).await;
    assert_eq!(status, ToolStatus::Failed, "{text}");
    assert!(text.starts_with("unknown help topic `workflow.stag`; call help() to list topics"), "{text}");
    let (_, near) = text.split_once("did you mean: ").unwrap_or_else(|| panic!("no neighbours:\n{text}"));
    let names: Vec<&str> = near.split(", ").map(str::trim).collect();
    assert!(names.len() <= 3 && names.contains(&"workflow.stage"), "{names:?}");
    assert!(answer(Registry::shared(), "zzz").unwrap_err().starts_with("unknown help topic `zzz`; call help() to list topics"));
}

#[test]
fn only_the_orchestrator_gets_the_tool() {
    let provider = HelpTools::new();
    assert_eq!(provider.tools(&tools_common::session_agent()).len(), 1);
    assert!(provider.tools(&tools_common::subagent(Role::Worker, false)).is_empty());
    assert!(provider.tools(&tools_common::subagent(Role::Orchestrator, true)).is_empty(), "depth 1 never gets it");
    let worker_at_zero = AgentInfo { role: Role::Worker, depth: 0, writes: true, mcp: Vec::new(), skills: None };
    assert!(provider.tools(&worker_at_zero).is_empty(), "only the orchestrator role");
}

#[test]
fn a_new_registry_row_appears_without_a_code_change() {
    let registry = with_rows(vec![demo("workflow.zzdemo.flag", "A demo flag", "demo help text", "demo why text", "zzdemo.flag = true")]);
    let list = topics(&registry);
    assert!(list.lines().any(|l| l.starts_with("workflow.zzdemo") && l.contains("1 key")), "the new table is listed:\n{list}");
    let table = answer(&registry, "workflow.zzdemo").unwrap();
    assert!(table.lines().any(|l| l.trim() == "workflow.zzdemo.flag"), "{table}");
    assert!(table.contains("A demo flag"), "{table}");
}
