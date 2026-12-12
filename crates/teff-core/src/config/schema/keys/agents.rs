//! `agents` keys: the `[agents.<name>]` tables of `workflow.toml` (ADR 0029).

use super::super::{Key, Strict};
use crate::config::rules::{EFFORT, ValueKind};

const BASES: ValueKind = ValueKind::Choice(&["orchestrator", "implementor", "worker", "explore", "reviewer", "utility"]);
const ENFORCE_LEVELS: ValueKind = ValueKind::Choice(&["off", "warn", "block"]);
const ON_UNAPPROVED: ValueKind = ValueKind::Choice(&["refuse", "stop", "kill"]);

pub fn rows() -> Vec<Key> {
    let list = |path: &'static str, doc: &'static str| Key::workflow(path, ValueKind::Text, doc).with_range("string[]");
    vec![
        Key::workflow("workflow.agents.*.base", BASES, "Built-in role the agent derives from; sets its ceiling; required for a new name"),
        Key::workflow("workflow.agents.*.description", ValueKind::Text, "Shown in /agents and in the spawn tool's list"),
        Key::workflow("workflow.agents.*.models", ValueKind::ModelList, "Models of the agent, first to last; the base role's list when unset"),
        Key::workflow("workflow.agents.*.effort", EFFORT, "Reasoning effort of the agent; the base role's when unset"),
        Key::workflow("workflow.agents.*.prompt", ValueKind::Text, "Markdown file with the agent's prompt, inside the project or the teff home; wins over the role file").trusted(),
        list("workflow.agents.*.skills", "Skills whose bodies are preloaded into the agent").locked(Strict::Subset),
        list("workflow.agents.*.tools", "Built-in tools the agent has; narrowing only beyond its base ceiling").locked(Strict::Subset).trusted(),
        list("workflow.agents.*.read", "Globs the agent may read").locked(Strict::Subset),
        list("workflow.agents.*.write", "Globs the agent may write; a brief's write set is intersected").locked(Strict::Subset).trusted(),
        list("workflow.agents.*.exec", "Shell command patterns the agent may run").locked(Strict::Subset).trusted(),
        Key::workflow("workflow.agents.*.network", ValueKind::Text, "off, ask, or a list of hosts, for MCP tools").with_range("off|ask|string[]").trusted(),
        list("workflow.agents.*.mcp", "MCP servers the agent may see").locked(Strict::Subset).trusted(),
        Key::workflow("workflow.agents.*.max_turns", ValueKind::Int { min: 1, max: 500 }, "Most model calls in one run of the agent").locked(Strict::Lower),
        Key::workflow("workflow.agents.*.budget_usd", ValueKind::Float { min: 0.0, max: 100_000.0 }, "Dollar cap of one run; a partial result is returned at the cap").locked(Strict::Lower),
        Key::workflow("workflow.agents.*.budget_tokens", ValueKind::Int { min: 1, max: 1_000_000_000 }, "Token cap of one run; a partial result is returned at the cap").locked(Strict::Lower),
        Key::workflow("workflow.agents.*.deviation.require_reason", ENFORCE_LEVELS, "Per-agent override: whether a deviation must say why").enforced(),
        Key::workflow("workflow.agents.*.deviation.on_unapproved", ON_UNAPPROVED, "Per-agent override: what an unapproved deviation leads to").locked(Strict::Order(&["refuse", "stop", "kill"])),
        Key::workflow("workflow.agents.*.deviation.stop_after", ValueKind::Int { min: 1, max: 50 }, "Per-agent override: unapproved deviations before the agent stops").locked(Strict::Lower),
        Key::workflow("workflow.agents.*.deviation.main_contract", ValueKind::Bool, "Per-agent override: the agent runs under its plan task's contract").locked(Strict::Bool(true)),
        list("workflow.agents.*.may_spawn", "Agents this one may start; only a depth-0 agent spawns").locked(Strict::Subset),
        Key::workflow("workflow.agents.*.id_prefix", ValueKind::Text, "One letter that starts the agent's display id; the base's initial when unset").with_range("one letter"),
    ]
}
