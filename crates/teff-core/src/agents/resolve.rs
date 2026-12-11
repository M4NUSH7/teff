//! Agent name to effective agent: built-in defaults, layered table, ceiling clamp.

use serde_json::Value;

use super::ceiling::{ceiling, clamp_list, clamp_network};
use super::{Access, AgentDef, AgentError, Base, EffectiveAgent, Network, ReturnShape};
use crate::agent::MAX_MODEL_CALLS;
use crate::config::{Role as ConfigRole, Settings, Workflow};
use crate::skills::RoleDefs;

/// The most turns an entry may ask for (plan section 6).
const MAX_TURNS: u32 = 500;
// [SOT:kernel:scout] Default turns of an explore agent.
const SCOUT_TURNS: u32 = 4;

fn invalid(name: &str, message: impl Into<String>) -> AgentError {
    AgentError::Invalid { name: name.to_string(), message: message.into() }
}

fn config_role(base: Base) -> ConfigRole {
    match base.role() {
        crate::protocol::Role::Orchestrator => ConfigRole::Orchestrator,
        crate::protocol::Role::Implementor => ConfigRole::Implementor,
        crate::protocol::Role::Worker => ConfigRole::Worker,
        crate::protocol::Role::Reviewer => ConfigRole::Reviewer,
        crate::protocol::Role::Utility => ConfigRole::Utility,
    }
}

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// A name an entry may carry: it becomes part of the agent id (`docs-writer-1`) and of a file name.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// A built-in role's entry exactly as v0.1 behaves, for default settings.
pub fn builtin(name: &str) -> Option<EffectiveAgent> {
    let base = Base::parse(name)?;
    Some(defaults(name, base, &Workflow::default()))
}

/// The entry before any table is applied: the base's tools, models, effort, MCP list and skills.
fn defaults(name: &str, base: Base, wf: &Workflow) -> EffectiveAgent {
    let (description, skills) = match base {
        Base::Explore => {
            let (_, preload) = RoleDefs::builtin_role(base.role());
            ("Answers read-only questions: reads and searches, cannot edit.".to_string(), preload)
        }
        other => RoleDefs::builtin_role(other.role()),
    };
    let role = base.role();
    let effort = &wf.effort;
    EffectiveAgent {
        name: name.to_string(),
        base,
        description: if Base::parse(name).is_some() { description } else { String::new() },
        models: wf.models_for(config_role(base)).map(<[_]>::to_vec).unwrap_or_default(),
        effort: match role {
            crate::protocol::Role::Orchestrator => &effort.orchestrator,
            crate::protocol::Role::Implementor => &effort.implementor,
            crate::protocol::Role::Worker => &effort.worker,
            crate::protocol::Role::Reviewer => &effort.reviewer,
            crate::protocol::Role::Utility => &effort.utility,
        }
        .clone(),
        prompt: None,
        skills,
        access: default_access(name, base, wf),
        max_turns: if base == Base::Explore { SCOUT_TURNS } else { MAX_MODEL_CALLS },
        budget_usd: None,
        budget_tokens: None,
        deviation: None,
        may_spawn: match base {
            Base::Orchestrator => texts(&["explore", "worker", "implementor", "reviewer"]),
            _ => Vec::new(),
        },
        id_prefix: base.initial(),
        returns: default_returns(base),
        slash: false,
        spawnable: true,
        prompt_text: None,
    }
}

/// The return shape an agent of `base` has when it names none.
pub(super) fn default_returns(base: Base) -> ReturnShape {
    match base {
        Base::Explore => ReturnShape::Ranges,
        Base::Reviewer => ReturnShape::Verdict,
        Base::Worker | Base::Implementor => ReturnShape::Record,
        Base::Orchestrator | Base::Utility => ReturnShape::Text,
    }
}

/// What the base does today: the tool sets of `tools/mod.rs`, the check shell, the role's MCP list.
fn default_access(name: &str, base: Base, wf: &Workflow) -> Access {
    let checks = [&wf.checks.typecheck, &wf.checks.test, &wf.checks.lint];
    let mcp_of = |key: &str| wf.mcp.get(key).cloned();
    let mcp = mcp_of(name).or_else(|| mcp_of(base.name())).or_else(|| mcp_of(base.role_key())).unwrap_or_default();
    let mut access = Access {
        tools: texts(&["read", "search"]),
        read: texts(&["**"]),
        write: Vec::new(),
        exec: Vec::new(),
        network: Network::Off,
        mcp,
    };
    match base {
        Base::Orchestrator => {
            access.tools = texts(&["*"]);
            access.write = texts(&["**"]);
            access.exec = texts(&["*"]);
            access.network = Network::Hosts(texts(&["*"]));
        }
        Base::Implementor | Base::Worker => {
            access.tools = texts(&["read", "search", "edit", "write"]);
            access.write = texts(&["**"]);
        }
        Base::Explore => {}
        Base::Reviewer => {
            access.tools = texts(&["read", "search", "shell"]);
            access.exec = checks.into_iter().flatten().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
        }
        Base::Utility => {
            access.tools = Vec::new();
            access.read = Vec::new();
        }
    }
    access
}

impl Base {
    /// The key a role's MCP list is filed under (`worker` for an explorer).
    fn role_key(self) -> &'static str {
        match self {
            Base::Explore => "worker",
            other => other.name(),
        }
    }
}

/// The table written for `name`, parsed; `None` when no layer defines one (`judge`, `default` never do).
pub fn def_of(name: &str, settings: &Settings) -> Result<Option<AgentDef>, AgentError> {
    if matches!(name, "judge" | "default") {
        return Ok(None);
    }
    match settings.workflow.agent_defs.get(name) {
        None => Ok(None),
        Some(Value::Object(_)) => serde_json::from_value(settings.workflow.agent_defs[name].clone())
            .map(Some)
            .map_err(|e| invalid(name, e.to_string())),
        Some(_) => Err(invalid(name, "must be a table")),
    }
}

/// The names with a table in the settings, in name order.
pub fn defined(settings: &Settings) -> Vec<String> {
    settings.workflow.agent_defs.keys().filter(|n| !matches!(n.as_str(), "judge" | "default")).cloned().collect()
}

/// The effective agent for a name from the loaded settings.
pub fn resolve(name: &str, settings: &Settings) -> Result<EffectiveAgent, AgentError> {
    resolve_checked(name, settings).map(|(agent, _)| agent)
}

/// [`resolve`], and the load warnings: one line per key the ceiling clamped or a rule ignored.
pub fn resolve_checked(name: &str, settings: &Settings) -> Result<(EffectiveAgent, Vec<String>), AgentError> {
    let def = def_of(name, settings)?;
    let own = Base::parse(name);
    let base = match (own, def.as_ref().and_then(|d| d.base)) {
        (Some(b), None) => b,
        (Some(b), Some(said)) if said == b => b,
        (Some(b), Some(_)) => return Err(invalid(name, format!("`base` of the built-in `{}` cannot change", b.name()))),
        (None, Some(said)) => said,
        (None, None) if def.is_some() => return Err(invalid(name, "`base` is required for a new agent")),
        (None, None) => return Err(AgentError::Unknown(name.to_string())),
    };
    if own.is_none() && !valid_name(name) {
        return Err(invalid(name, "a name takes a-z, 0-9, `-` and `_`, and does not start with `-`"));
    }
    let mut agent = defaults(name, base, &settings.workflow);
    let mut notes = Vec::new();
    let Some(def) = def else { return Ok((agent, notes)) };
    let at = |key: &str| format!("agents.{name}.{key}");

    if let Some(text) = def.description {
        agent.description = text;
    }
    if let Some(models) = def.models.filter(|m| !m.is_empty()) {
        agent.models = models;
    }
    if let Some(effort) = def.effort {
        if !matches!(effort.as_str(), "low" | "medium" | "high") {
            return Err(invalid(name, format!("effort must be low, medium or high, got `{effort}`")));
        }
        agent.effort = effort;
    }
    agent.prompt = def.prompt.filter(|p| !p.trim().is_empty());
    if let Some(skills) = def.skills {
        agent.skills = skills;
    }
    if let Some(turns) = def.max_turns {
        if !(1..=MAX_TURNS).contains(&turns) {
            return Err(invalid(name, format!("max_turns must be 1 to {MAX_TURNS}, got {turns}")));
        }
        agent.max_turns = turns;
    }
    if let Some(usd) = def.budget_usd {
        if !usd.is_finite() || usd <= 0.0 {
            return Err(invalid(name, format!("budget_usd must be above 0, got {usd}")));
        }
        agent.budget_usd = Some(usd);
    }
    if let Some(tokens) = def.budget_tokens {
        if tokens == 0 {
            return Err(invalid(name, "budget_tokens must be above 0"));
        }
        agent.budget_tokens = Some(tokens);
    }
    agent.deviation = def.deviation;
    agent.prompt_text = def.prompt_text.filter(|p| !p.trim().is_empty());
    if let Some(shape) = def.returns {
        agent.returns = shape;
    }
    if let Some(slash) = def.slash {
        agent.slash = slash;
    }
    if let Some(spawnable) = def.spawnable {
        agent.spawnable = spawnable;
    }
    if let Some(prefix) = def.id_prefix {
        if !prefix.is_ascii_alphabetic() {
            return Err(invalid(name, format!("id_prefix is one letter, got `{prefix}`")));
        }
        agent.id_prefix = prefix.to_ascii_uppercase();
    }

    // Requested access over the base's defaults, then one clamp: no path skips it.
    let mut access = agent.access.clone();
    for (slot, wanted) in [
        (&mut access.tools, def.tools),
        (&mut access.read, def.read),
        (&mut access.write, def.write),
        (&mut access.exec, def.exec),
        (&mut access.mcp, def.mcp),
    ] {
        if let Some(items) = wanted {
            *slot = items;
        }
    }
    if let Some(network) = def.network {
        access.network = network;
    }
    let (clamped, clamp_notes) = clamp(name, base, access);
    agent.access = clamped;
    notes.extend(clamp_notes);

    if let Some(spawn) = def.may_spawn {
        if base == Base::Orchestrator {
            agent.may_spawn = spawn;
        } else if !spawn.is_empty() {
            notes.push(format!("{}: only a depth-0 agent spawns; ignored", at("may_spawn")));
        }
    }
    Ok((agent, notes))
}

/// `access` cut down to the ceiling of `base`; one note per key that changed.
fn clamp(name: &str, base: Base, access: Access) -> (Access, Vec<String>) {
    let ceil = ceiling(base);
    let mut notes = Vec::new();
    let mut cut = |key: &str, requested: Vec<String>, allowed: &[String]| {
        let (kept, dropped) = clamp_list(requested, allowed);
        if !dropped.is_empty() {
            notes.push(format!("agents.{name}.{key}: {} above the {} ceiling; dropped", dropped.join(", "), base.name()));
        }
        kept
    };
    let tools = cut("tools", access.tools, &ceil.tools);
    let read = cut("read", access.read, &ceil.read);
    let write = cut("write", access.write, &ceil.write);
    let exec = cut("exec", access.exec, &ceil.exec);
    let mcp = cut("mcp", access.mcp, &ceil.mcp);
    let (network, note) = clamp_network(access.network, &ceil.network);
    if let Some(note) = note {
        notes.push(format!("agents.{name}.network: {note} ({} ceiling)", base.name()));
    }
    (Access { tools, read, write, exec, network, mcp }, notes)
}

/// The load warnings of every table: clamps, rejected values, and `may_spawn` names that are no agent.
pub fn check(settings: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    for name in defined(settings) {
        match resolve_checked(&name, settings) {
            Ok((agent, notes)) => {
                out.extend(notes);
                for target in &agent.may_spawn {
                    if matches!(resolve(target, settings), Err(AgentError::Unknown(_))) {
                        out.push(format!("agents.{name}.may_spawn: `{target}` is not an agent"));
                    }
                }
            }
            Err(e) => out.push(e.to_string()),
        }
    }
    out
}
