//! `sot_propose` (plan 26.3): the depth-0 agent's only way to add a keyword. The call asks
//! for a one-key confirmation in manual and auto; yolo skips it.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::SotState;
use super::vocab::{Keyword, check_description, check_name, compile};
use crate::tool::{
    Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider,
};

/// Gives `sot_propose` to the session's own agent only.
pub struct ProposeTools {
    state: Arc<SotState>,
}

impl ProposeTools {
    pub fn new(state: Arc<SotState>) -> Self {
        ProposeTools { state }
    }
}

impl ToolProvider for ProposeTools {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if agent.depth == 0 {
            vec![Arc::new(ProposeTool::new(self.state.clone()))]
        } else {
            Vec::new()
        }
    }
}

pub struct ProposeTool {
    def: ToolDef,
    state: Arc<SotState>,
}

impl ProposeTool {
    pub fn new(state: Arc<SotState>) -> Self {
        ProposeTool {
            def: ToolDef {
                name: "sot_propose".into(),
                description: "Propose a new source-of-truth keyword for the project vocabulary. \
                              The user confirms it; then files can be tagged [SOT:NAME]."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "[A-Z][A-Z0-9_]{0,31}"},
                        "description": {"type": "string", "description": "1 to 120 characters"},
                        "paths": {"type": "array", "items": {"type": "string"},
                                  "description": "project-relative globs"}
                    },
                    "required": ["name", "description"]
                }),
                read_only: false,
            },
            state,
        }
    }

    fn keyword(&self, input: &Value) -> Result<Keyword, String> {
        let text = |key: &str| -> Result<String, String> {
            match input.get(key) {
                Some(Value::String(s)) => Ok(s.trim().to_string()),
                Some(_) => Err(format!("`{key}` must be a string")),
                None => Err(format!("missing `{key}`")),
            }
        };
        let name = text("name")?;
        check_name(&name)?;
        let description = check_description(&text("description")?)?;
        let paths = match input.get("paths") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|i| i.as_str().map(str::to_string).ok_or("`paths` must be strings"))
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err("`paths` must be a list of globs".into()),
        };
        compile(&paths)?;
        let v = self.state.snapshot();
        if v.is_broken() {
            return Err(super::SotError::Broken.to_string());
        }
        if v.get(&name).is_some() {
            return Err(format!("{name} is already a keyword"));
        }
        Ok(Keyword {
            name,
            description,
            active: true,
            paths,
        })
    }
}

impl Tool for ProposeTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input.get("name").and_then(Value::as_str).unwrap_or("").chars().take(80).collect()
    }

    /// One action that always asks. It names the `.teff` folder (never `sot.toml`, which no
    /// write may name) as a write inside the project, so yolo's in-project rule skips the
    /// question while manual and auto ask it.
    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let k = self.keyword(input)?;
        let line = format!("add keyword {}: {}", k.name, k.description);
        let mut action = Action::new(ActionKind::Write, line.clone());
        action.paths.push(cx.root.join(".teff"));
        action.ask = Some(line);
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let k = match self.keyword(&input) {
                Ok(k) => k,
                Err(e) => return ToolOutput::failed(e),
            };
            let name = k.name.clone();
            match self.state.update(|v| v.add(k)) {
                Ok(()) => ToolOutput::ok(format!("added {name}")).with_summary(format!("added {name}")),
                Err(e) => ToolOutput::failed(e.to_string()),
            }
        })
    }
}
