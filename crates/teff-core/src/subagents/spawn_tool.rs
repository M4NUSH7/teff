//! The `spawn` tool: the orchestrator's way to start subagents. It does not exist at depth 1.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::{Manager, Pending, SpawnRequest, SubRole, SubagentResult, label_of};
use crate::agents::{self, AgentError};
use crate::config::Settings;
use crate::engine::wait_cancel;
use crate::mailbox::Mailbox;
use crate::message_tool::{paused_text, unseen_from};
use crate::protocol::{Role, ToolStatus};
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

const MAX_AGENTS: usize = 6;

pub struct SpawnTools {
    manager: Arc<Manager>,
    /// The agents the orchestrator may name; `None`: the four built-in sub-roles.
    names: Option<Vec<(String, String)>>,
}

impl SpawnTools {
    pub fn new(manager: Arc<Manager>) -> Self {
        SpawnTools { manager, names: None }
    }

    /// The tool lists the spawnable agents from the settings (built-ins first, then name order).
    pub fn with_settings(mut self, settings: &Settings) -> Self {
        self.names = spawnable(settings);
        self
    }
}

impl ToolProvider for SpawnTools {
    /// Depth 0 only: a subagent's list is built without the tool.
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 0 && agent.role == Role::Orchestrator {
            vec![Arc::new(SpawnTool::new(self.manager.clone(), self.names.clone()))]
        } else {
            Vec::new()
        }
    }
}

/// `(name, description)` of each agent the orchestrator may spawn; `None` when no settings resolve.
// [SOT:agents:spawn-line] Every spawnable agent, built-ins first, then the file agents in name order.
fn spawnable(settings: &Settings) -> Option<Vec<(String, String)>> {
    let orchestrator = agents::resolve("orchestrator", settings).ok()?;
    let plain = ["explore", "worker", "implementor", "reviewer"];
    if orchestrator.may_spawn != plain {
        return Some(
            orchestrator
                .may_spawn
                .iter()
                .filter_map(|name| agents::resolve(name, settings).ok().filter(|a| a.base.sub_role().is_some() && a.spawnable))
                .map(|a| (a.name, a.description))
                .collect(),
        );
    }
    let mut names: Vec<String> = plain.iter().map(|n| n.to_string()).collect();
    for name in agents::defined(settings) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Some(
        names
            .iter()
            .filter_map(|name| agents::resolve(name, settings).ok())
            .filter(|a| a.base.sub_role().is_some() && a.spawnable)
            .map(|a| (a.name, a.description))
            .collect(),
    )
}

struct SpawnTool {
    def: ToolDef,
    manager: Arc<Manager>,
}

impl SpawnTool {
    fn new(manager: Arc<Manager>, names: Option<Vec<(String, String)>>) -> Self {
        let mut description = String::from(
            "Start 1 to 6 subagents and wait for their typed returns. Roles: explore (read-only \
             search), worker (easy edits), implementor (hard edits), reviewer (checks finished work). \
             A writer gets only its write_set; writers run one at a time, even with separate write sets.",
        );
        let mut item = json!({
            "type": "object",
            "properties": {
                "role": {"type": "string", "enum": ["explore", "worker", "implementor", "reviewer"]},
                "goal": {"type": "string"},
                "context": {"type": "array", "items": {"type": "string"}},
                "write_set": {"type": "array", "items": {"type": "string"}},
                "checks": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["role", "goal", "context"]
        });
        if let Some(names) = &names {
            let list: Vec<String> = names
                .iter()
                .map(|(n, d)| {
                    let entry = if d.is_empty() { n.clone() } else { format!("{n} ({d})") };
                    entry.chars().take(100).collect::<String>()
                })
                .collect();
            description.push_str(&format!(" Name an agent instead of a role to use its own entry. Agents you may start: {}.", list.join("; ")));
            item["properties"]["agent"] = json!({"type": "string", "enum": names.iter().map(|(n, _)| n).collect::<Vec<_>>()});
            item["required"] = json!(["goal", "context"]);
        }
        let def = ToolDef {
            name: "spawn".into(),
            description,
            schema: json!({
                "type": "object",
                "properties": {"agents": {"type": "array", "minItems": 1, "maxItems": MAX_AGENTS, "items": item}},
                "required": ["agents"]
            }),
            read_only: false,
        };
        SpawnTool { def, manager }
    }
}

fn strings(item: &Value, key: &str) -> Result<Vec<String>, String> {
    match item.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(String::from).ok_or_else(|| format!("`{key}` must be an array of strings; next: pass a JSON array of strings")))
            .collect(),
        Some(_) => Err(format!("`{key}` must be an array of strings; next: pass a JSON array of strings")),
    }
}

fn parse(input: &Value, cx: &ToolCx) -> Result<Vec<SpawnRequest>, String> {
    let agents = input.get("agents").and_then(Value::as_array).ok_or("missing `agents`")?;
    if agents.is_empty() || agents.len() > MAX_AGENTS {
        return Err(format!("`agents` takes 1 to {MAX_AGENTS} entries, got {}; next: send between 1 and {MAX_AGENTS} entries", agents.len()));
    }
    agents
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let at = |e: String| format!("agents[{i}]: {e}");
            let named = item.get("agent").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty());
            let said = item.get("role").and_then(Value::as_str);
            let role = match (named, said) {
                (None, None) => return Err(at("missing `role` or `agent`".into())),
                (_, Some(text)) => Some(SubRole::parse(text).ok_or_else(|| at(format!("unknown role `{text}`")))?),
                (Some(_), None) => None,
            };
            let name = named.map_or_else(|| role.map_or("", SubRole::label).to_string(), str::to_string);
            let role = pick_agent(&name, named.is_some(), role, &cx.settings).map_err(at)?;
            let goal = item.get("goal").and_then(Value::as_str).map(str::trim).filter(|g| !g.is_empty());
            let goal = goal.ok_or_else(|| at("missing `goal`".into()))?.to_string();
            let context: Vec<PathBuf> = strings(item, "context").map_err(at)?.iter().map(|p| cx.resolve(p)).collect();
            Ok(SpawnRequest {
                role,
                task: None,
                goal,
                context,
                write_set: strings(item, "write_set").map_err(at)?,
                checks: strings(item, "checks").map_err(at)?,
                commands: Vec::new(),
                agent: named.map(str::to_string),
            })
        })
        .collect()
}

/// The spawn role of entry `name` once it exists, may be spawned, is spawnable and agrees with any `role` given.
fn pick_agent(name: &str, by_name: bool, said: Option<SubRole>, settings: &Settings) -> Result<SubRole, String> {
    let entry = agents::resolve(name, settings).map_err(|e| match e {
        AgentError::Unknown(n) => format!("unknown agent `{n}`"),
        other => other.to_string(),
    })?;
    if !entry.spawnable {
        return Err(if entry.slash {
            format!("agent `{name}` is user-only; the user starts it with /{name}")
        } else {
            format!("agent `{name}` is user-only and has no slash command; ask the user to enable slash in its file")
        });
    }
    let orchestrator = agents::resolve("orchestrator", settings).map_err(|e| e.to_string())?;
    let plain = ["explore", "worker", "implementor", "reviewer"];
    if orchestrator.may_spawn != plain && !orchestrator.may_spawn.iter().any(|n| n == name) {
        let allowed = orchestrator.may_spawn.join(", ");
        return Err(format!("`{name}` is not in may_spawn of the orchestrator ({allowed}); next: spawn one of {allowed}"));
    }
    let kind = entry
        .base
        .sub_role()
        .ok_or_else(|| format!("`{name}` has base {} and cannot be spawned", entry.base.name()))?;
    match said {
        Some(role) if by_name && role != kind => Err(format!(
            "`role` says {} but agent `{name}` is a {}; next: set role to {}",
            role.label(),
            kind.label(),
            kind.label()
        )),
        _ => Ok(kind),
    }
}

/// `{agent} {role} ok|failed{ (unverified)}`, then the return JSON (or why there is none).
pub(super) fn result_text(r: &SubagentResult) -> String {
    let flag = if r.verified == Some(false) { " (unverified)" } else { "" };
    let body = r.ret.as_ref().map_or_else(|| r.summary.clone(), Value::to_string);
    format!("{} {} {}{flag}\n{body}", r.agent.0, label_of(&r.agent), if r.ok { "ok" } else { "failed" })
}

impl Tool for SpawnTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        let n = input.get("agents").and_then(Value::as_array).map_or(0, Vec::len);
        format!("{n} agents")
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let requests = parse(input, cx)?;
        let mut action = Action::new(ActionKind::Other, format!("spawn {} agents", requests.len()));
        // The classifier reads these: a write_set path outside the project makes the spawn a WriteOut.
        action.paths = requests.iter().flat_map(|r| r.write_set.iter().map(|p| cx.resolve(p))).collect();
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let requests = match parse(&input, cx) {
                Ok(r) => r,
                Err(e) => return ToolOutput::failed(e),
            };
            let Some(spawn_cx) = self.manager.cx_of_tool(cx) else {
                return ToolOutput::failed("subagents are not ready: the engine has not started a turn yet");
            };
            let count = requests.len();
            // Held from the start: an agent that asks a question finds a responder.
            let _waiting = self.manager.waiter(&cx.session);
            let pendings: Vec<Pending> = requests.into_iter().map(|r| self.manager.submit(spawn_cx.clone(), r)).collect();
            let started: HashSet<_> = pendings.iter().map(|p| p.agent.clone()).collect();
            let mailbox = self.manager.shared().and_then(|s| s.get::<Mailbox>());
            let mut rest: std::vec::IntoIter<Pending> = pendings.into_iter();
            let mut cancel = cx.cancel.clone();
            let mut results = Vec::with_capacity(count);
            while let Some(mut pending) = rest.next() {
                tokio::select! {
                    result = pending.wait() => results.push(result),
                    // [SOT:msg:yield] An open blocking message from one of these agents ends the wait; the rest keep running.
                    open = async {
                        match &mailbox {
                            Some(mailbox) => unseen_from(mailbox, &cx.session, &started).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let left: Vec<Pending> = std::iter::once(pending).chain(rest).collect();
                        let landed = left.iter().filter(|p| self.manager.has_result(&p.agent)).count();
                        let (finished, running) = (results.len() + landed, left.len() - landed);
                        self.manager.park(std::mem::take(&mut results));
                        for p in left {
                            p.abandon(&self.manager);
                        }
                        if let Some(mailbox) = &mailbox {
                            mailbox.mark_seen(&open.iter().map(|m| m.id).collect::<Vec<_>>());
                        }
                        let max = cx.settings.workflow.agents.digest_max as usize;
                        return ToolOutput::ok(paused_text(running, finished, &open, max)).with_summary(format!("{} open messages", open.len()));
                    }
                    () = wait_cancel(&mut cancel) => {
                        let left: Vec<Pending> = std::iter::once(pending).chain(rest).collect();
                        let landed = left.iter().filter(|p| self.manager.has_result(&p.agent)).count();
                        let (finished, running) = (results.len() + landed, left.len() - landed);
                        self.manager.park(std::mem::take(&mut results));
                        for p in left {
                            p.abandon(&self.manager);
                        }
                        let done = if finished > 0 { format!(" and {finished} already finished") } else { String::new() };
                        let mut out = ToolOutput::failed(format!(
                            "cancelled; {running} agents still running{done} - their results come with your next turn"
                        ));
                        out.status = ToolStatus::Cancelled;
                        return out;
                    }
                }
            }
            let text = results.iter().map(result_text).collect::<Vec<_>>().join("\n");
            ToolOutput::ok(text).with_summary(format!("{count} agents"))
        })
    }
}
