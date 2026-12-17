//! The `help` tool: the generated reference for one topic, offered to the orchestrator only and costing tokens only when called.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::agents::files::AGENT_FILE_KEYS;
use crate::commands::primaries;
use crate::config::schema::{Key, Registry};
use crate::engine::EngineBuilder;
use crate::hooks::HookKind;
use crate::protocol::Role;
use crate::session::Prepared;
use crate::tokens;
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

/// The footer that closes the topic list.
const FOOTER: &str = "call help(\"<topic>\") for one item";
/// The longest topic list, footer included.
const MAX_LINES: usize = 120;
/// The token budget of one topic's answer.
const CAP: usize = 600;
/// How far a name may be from the typed topic and still count as a neighbour.
const NEAR: usize = 3;

// [SOT:help:tool] Provides `help` to the depth-0 orchestrator.
pub struct HelpTools;

impl HelpTools {
    pub fn new() -> Self {
        HelpTools
    }
}

impl Default for HelpTools {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolProvider for HelpTools {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 0 && agent.role == Role::Orchestrator {
            vec![Arc::new(HelpTool::new())]
        } else {
            Vec::new()
        }
    }
}

struct HelpTool {
    def: ToolDef,
}

impl HelpTool {
    fn new() -> Self {
        let def = ToolDef {
            name: "help".into(),
            description: "Look up how teff works: help() lists topics; help(\"workflow.stage\") shows one.".into(),
            schema: json!({
                "type": "object",
                "properties": {"topic": {"type": "string"}}
            }),
            read_only: true,
        };
        HelpTool { def }
    }
}

fn topic_of(input: &Value) -> Option<&str> {
    input.get("topic").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty())
}

impl Tool for HelpTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        topic_of(input).unwrap_or("").chars().take(80).collect()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let display = match topic_of(input) {
            Some(topic) => format!("help {topic}"),
            None => "help".to_string(),
        };
        Ok(vec![Action::new(ActionKind::Read, display)])
    }

    fn call<'a>(&'a self, input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(topic) = topic_of(&input) else {
                return ToolOutput::ok(topics(Registry::shared()));
            };
            match answer(Registry::shared(), topic) {
                Ok(text) => ToolOutput::ok(text),
                Err(error) => ToolOutput::failed(error),
            }
        })
    }
}

/// The topic list `help()` returns, built from `registry`, `HookKind::ALL`, `AGENT_FILE_KEYS` and the primaries.
pub fn topics(registry: &Registry) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (table, count) in tables(registry) {
        lines.push(format!("{table}  ({})", keys(count)));
    }
    lines.push(format!("hooks  ({})", keys(HookKind::ALL.len())));
    lines.extend(HookKind::ALL.iter().map(|kind| format!("hook.{}  {}", kind.as_str(), kind.doc())));
    lines.extend(AGENT_FILE_KEYS.iter().map(|(key, _)| format!("agent.{key}")));
    lines.push("command  slash commands".to_string());
    lines.truncate(MAX_LINES - 1);
    lines.push(FOOTER.to_string());
    lines.join("\n")
}

/// The reference for one topic, cut to 600 tokens; an unknown topic is an error naming the nearest ones.
pub fn answer(registry: &Registry, topic: &str) -> Result<String, String> {
    let topic = topic.trim();
    if topic.is_empty() {
        return Ok(topics(registry));
    }
    let text = if topic == "command" {
        Some(command_text())
    } else if topic == "agent" {
        agent_text(None)
    } else if let Some(key) = topic.strip_prefix("agent.") {
        agent_text(Some(key))
    } else if topic == "hooks" {
        rows_text(registry, "hooks")
    } else if let Some(event) = topic.strip_prefix("hook.") {
        hook_text(event)
    } else if topic.starts_with("workflow.") {
        rows_text(registry, topic)
    } else {
        None
    };
    text.map(|text| cut(text, topic)).ok_or_else(|| unknown(registry, topic))
}

/// Registers the tool in the engine's tool list.
pub fn install(b: &mut EngineBuilder, _p: &Prepared) {
    b.tools(Arc::new(HelpTools::new()));
}

/// Every `workflow.` table in registry order, with its row count.
fn tables(registry: &Registry) -> Vec<(String, usize)> {
    let mut out: Vec<(&str, usize)> = Vec::new();
    for key in registry.all() {
        let Some(rest) = key.path.strip_prefix("workflow.") else {
            continue;
        };
        let Some(table) = rest.split('.').next().filter(|t| !t.is_empty()) else {
            continue;
        };
        if let Some(entry) = out.iter_mut().find(|entry| entry.0 == table) {
            entry.1 += 1;
        } else {
            out.push((table, 1));
        }
    }
    out.into_iter().map(|(table, count)| (format!("workflow.{table}"), count)).collect()
}

/// `3 keys`, `1 key`.
fn keys(count: usize) -> String {
    match count {
        1 => "1 key".to_string(),
        n => format!("{n} keys"),
    }
}

/// The registry rows of `topic`: the row itself, or every row under `topic.`.
fn rows_text(registry: &Registry, topic: &str) -> Option<String> {
    let prefix = format!("{topic}.");
    let mut out = String::new();
    for key in registry.all() {
        if key.path == topic || key.path.starts_with(&prefix) {
            row_block(key, &mut out);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn row_block(key: &Key, out: &mut String) {
    out.push_str(&format!("{}\n", key.path));
    out.push_str(&format!("type {} {}\n", key.kind.0.type_name(), key.range_text().unwrap_or_default()));
    out.push_str(&format!("default {}\n", key.default_text()));
    out.push_str(&format!("{}\n", key.doc));
    for (label, text) in [("help", &key.help), ("why", &key.why), ("example", &key.example)] {
        if !text.trim().is_empty() {
            out.push_str(&format!("{label}: {text}\n"));
        }
    }
}

/// One hook event: its doc, how to set it, and whether an agent hook may run on it.
fn hook_text(event: &str) -> Option<String> {
    let kind = HookKind::ALL.into_iter().find(|kind| kind.as_str() == event)?;
    let mut out = format!("{}\nset it with [[hooks]] event = \"{}\" in config.toml\n", kind.doc(), kind.as_str());
    if kind.is_boundary() {
        out.push_str("an agent hook is allowed: agent = \"name\"\n");
    }
    Some(out)
}

/// The agent file keys: all of them, or one with its doc and where it lives.
fn agent_text(key: Option<&str>) -> Option<String> {
    match key {
        None => Some(AGENT_FILE_KEYS.iter().map(|(name, _)| format!("agent.{name}\n")).collect()),
        Some(name) => {
            let (_, doc) = AGENT_FILE_KEYS.iter().find(|(known, _)| *known == name)?;
            Some(format!("{name}\n{doc}\nfile: .teff/agents/{{prefix}}.{{name}}.toml\n"))
        }
    }
}

/// The listed commands, one per line.
fn command_text() -> String {
    let mut out = String::new();
    for primary in primaries::table().iter().filter(|p| p.listed) {
        out.push_str(&format!("{}  {}\n", primary.name, primary.summary));
    }
    out
}

/// `text` cut at a line end to the token cap, with a pointer to the next topic.
fn cut(text: String, topic: &str) -> String {
    if tokens::count(&text) <= CAP {
        return text;
    }
    let mut kept: Vec<&str> = Vec::new();
    for line in text.lines() {
        kept.push(line);
        if tokens::count(&kept.join("\n")) > CAP {
            kept.pop();
            break;
        }
    }
    let mut out = kept.join("\n");
    out.push('\n');
    out.push_str(&format!("... more: help(\"{topic}.<sub>\")"));
    out
}

/// The failure of an unknown topic, with up to three near names.
fn unknown(registry: &Registry, topic: &str) -> String {
    let mut message = format!("unknown help topic `{topic}`; call help() to list topics");
    let mut scored: Vec<(usize, String)> = names(registry).into_iter().map(|name| (distance(topic, &name), name)).collect();
    scored.sort();
    let near: Vec<String> = scored.into_iter().filter(|(d, _)| *d <= NEAR).take(3).map(|(_, name)| name).collect();
    if !near.is_empty() {
        message.push_str(&format!("\ndid you mean: {}", near.join(", ")));
    }
    message
}

/// Every name `help()` lists.
fn names(registry: &Registry) -> Vec<String> {
    let mut names: Vec<String> = tables(registry).into_iter().map(|(table, _)| table).collect();
    names.push("hooks".to_string());
    names.extend(HookKind::ALL.iter().map(|kind| format!("hook.{}", kind.as_str())));
    names.push("agent".to_string());
    names.extend(AGENT_FILE_KEYS.iter().map(|(key, _)| format!("agent.{key}")));
    names.push("command".to_string());
    names
}

/// Levenshtein distance, for the nearest-name hint.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur: Vec<usize> = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}