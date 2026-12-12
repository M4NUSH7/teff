//! The `skill` tool: the model loads a body by name (proposal 8 step 3). Every agent has it, cut to its `skills` list when it has one.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::SkillSet;
use super::log::{How, InvocationLog};
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

pub const SKILL_TOOL: &str = "skill";

pub struct SkillTools {
    skills: SkillSet,
    log: Arc<InvocationLog>,
}

impl SkillTools {
    pub fn new(skills: impl Into<SkillSet>, log: Arc<InvocationLog>) -> Self {
        SkillTools { skills: skills.into(), log }
    }
}

impl ToolProvider for SkillTools {
    /// No enabled skill, no tool: nothing in the cached prefix for a project without skills.
    /// An orchestrator's prefix build (a new session, or `rebuild_prefix`) reloads the skills first.
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 0 {
            self.skills.reload();
        }
        // An explicit empty list means no skill tool.
        if agent.skills.as_ref().is_some_and(Vec::is_empty) || self.skills.get().enabled().next().is_none() {
            return Vec::new();
        }
        vec![Arc::new(SkillTool::new(self.skills.clone(), self.log.clone(), agent.skills.clone()))]
    }
}

struct SkillTool {
    def: ToolDef,
    skills: SkillSet,
    log: Arc<InvocationLog>,
    /// The only names it loads; `None` loads every enabled skill.
    allowed: Option<Vec<String>>,
}

impl SkillTool {
    fn new(skills: SkillSet, log: Arc<InvocationLog>, allowed: Option<Vec<String>>) -> Self {
        let def = ToolDef {
            name: SKILL_TOOL.into(),
            description: "Load a skill by name from the skills list. Returns its instructions, with its directory \
                on the first line so you can read its reference files by path."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {"name": {"type": "string"}},
                "required": ["name"]
            }),
            read_only: true,
        };
        SkillTool { def, skills, log, allowed }
    }
}

fn name_of(input: &Value) -> Result<&str, String> {
    input.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| "missing `name`".into())
}

impl Tool for SkillTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        name_of(input).unwrap_or("").chars().take(80).collect()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let name = name_of(input)?;
        Ok(vec![Action::new(ActionKind::Read, format!("load skill {name}"))])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let name = match name_of(&input) {
                Ok(n) => n,
                Err(e) => return ToolOutput::failed(e),
            };
            let skills = self.skills.get();
            let Some(skill) = skills.get(name) else {
                let names: Vec<&str> = skills.enabled().map(|s| s.name.as_str()).collect();
                return ToolOutput::failed(format!("unknown skill `{name}`; enabled skills: {}", names.join(", ")));
            };
            if let Some(allowed) = &self.allowed
                && !allowed.iter().any(|a| a == name)
            {
                let may = allowed.join(", ");
                return ToolOutput::failed(format!("skill `{name}` is not in this agent's skills; it may load: {may}"));
            }
            self.log.record(&cx.session, cx.turn, skill, How::Model);
            ToolOutput::ok(skill.loaded()).with_summary(format!("skill {}", skill.name))
        })
    }
}
