use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{PlanGate, StatedPlan, TasksExt};
use crate::protocol::Event;
use crate::tool::{
    Action, ActionError, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider,
};

pub const PLAN_REFUSAL_LIMIT: u32 = 3;

pub(super) struct PlanTools(pub Arc<PlanGate>);
struct PlanTool {
    gate: Arc<PlanGate>,
    def: ToolDef,
    tasks: Option<Arc<dyn TasksExt>>,
}

impl ToolProvider for PlanTools {
    fn tools(&self, agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let tasks = self
            .0
            .tasks
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|_| agent.depth == 0);
        if agent.depth > 0 && agent.writes {
            return Vec::new();
        }
        if !self.0.enforced(agent.role) && !(tasks.is_some() && agent.depth == 0) {
            return Vec::new();
        }
        let mut schema = json!({"type": "object", "required": ["summary"], "properties": {
            "summary": {"type": "string", "description": "One line: what changes and where (at most 200 characters)."},
            "steps": {"type": "array", "items": {"type": "string"}, "description": "Numbered steps in order, 2 to 12, one line each. Required when the turn asks for steps."}
        }});
        if let Some(t) = &tasks {
            schema["properties"]["tasks"] = t.schema();
        }
        vec![Arc::new(PlanTool { gate: self.0.clone(), tasks, def: ToolDef {
            name: "plan".into(), read_only: true, schema,
            description: "State your plan before changing anything. Required before the first write, edit, shell command that is not read-only, or spawn of each turn. Call again to revise; the latest plan counts.".into(),
        } })]
    }
}

#[derive(Deserialize)]
struct Input {
    summary: String,
    #[serde(default)]
    steps: Vec<String>,
}

impl PlanTool {
    fn validate(&self, value: &Value) -> Result<StatedPlan, ActionError> {
        let input: Input = serde_json::from_value(value.clone())
            .map_err(|e| ActionError::Invalid(e.to_string()))?;
        let line =
            |s: &str| !s.trim().is_empty() && s.chars().count() <= 200 && !s.contains(['\r', '\n']);
        if !line(&input.summary) {
            return Err(ActionError::Invalid(
                "summary must be one non-empty line of at most 200 characters".into(),
            ));
        }
        if input.steps.len() == 1 || input.steps.len() > 12 || input.steps.iter().any(|s| !line(s))
        {
            return Err(ActionError::Invalid(
                "steps must contain 2 to 12 non-empty lines of at most 200 characters each".into(),
            ));
        }
        let tasks = value.get("tasks").cloned();
        let task_count = if let Some(tasks) = &tasks {
            self.tasks
                .as_ref()
                .ok_or_else(|| {
                    ActionError::Invalid("tasks are not available in this session".into())
                })?
                .validate(tasks)
                .map_err(ActionError::Invalid)?
        } else {
            0
        };
        Ok(StatedPlan {
            summary: input.summary,
            steps: input.steps,
            tasks,
            task_count,
            revision: 0,
        })
    }
}

impl Tool for PlanTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }
    fn repeat_limit(&self) -> Option<u32> {
        Some(PLAN_REFUSAL_LIMIT)
    }
    fn target(&self, input: &Value) -> String {
        input
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(80)
            .collect()
    }
    fn actions(&self, input: &Value, _: &ToolCx) -> Result<Vec<Action>, ActionError> {
        self.validate(input)?;
        Ok(Vec::new())
    }
    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let mut plan = match self.validate(&input) {
                Ok(p) => p,
                Err(e) => return ToolOutput::failed(e.to_string()),
            };
            let gate_round = cx.agent.is_none() && self.gate.in_gate_round(&cx.session, cx.turn);
            let changed = {
                let mut state = self.gate.state();
                let key = (cx.session.clone(), cx.turn, cx.agent.clone());
                let changed = state.changed.contains(&key);
                let revising = state.revise.remove(&key);
                if revising {
                    state.plan_calls.remove(&key);
                }
                let calls = state.plan_calls.entry(key.clone()).or_default();
                *calls = calls.saturating_add(1);
                let calls = *calls;
                if !revising
                    && (calls > 2
                        || (calls > 1
                            && state.plans.get(&key).is_some_and(|previous| {
                                previous.summary == plan.summary
                                    && previous.steps == plan.steps
                                    && !(gate_round && previous.task_count == 0 && plan.task_count > 0)
                            })))
                {
                    return ToolOutput::failed(
                        if gate_round {
                            format!("plan already recorded ({calls} calls this turn); stop now and end your reply: the gate checks the plan when you stop")
                        } else if calls >= 3 {
                            format!("plan already recorded ({calls} calls this turn); stop calling plan. Make the change or reply to the user")
                        } else if changed {
                            "plan already recorded and the change is made; do not call plan again. Reply to the user with what you did, or make the next change".into()
                        } else {
                            "plan already recorded; do not call plan again. Make the change now, or reply to the user if the work is done".into()
                        },
                    );
                }
                if let Some(previous) = state.plans.get(&key) {
                    plan.revision = previous.revision.saturating_add(1);
                }
                state.plans.insert(key, plan.clone());
                changed
            };
            let form = if plan.task_count > 0 {
                format!("{} tasks", plan.task_count)
            } else if plan.steps.len() >= 2 {
                format!("{} steps", plan.steps.len())
            } else {
                "one line".into()
            };
            let mut content = format!("plan recorded ({form})");
            if gate_round {
                if plan.task_count > 0 {
                    content.push_str("; stop now and end your reply: the gate checks the plan when you stop, and nothing may change before then");
                } else {
                    content.push_str("; the gate needs tasks: call plan again with tasks (id, title, steps, write_set, verification), then end your reply");
                }
            } else {
                if self
                    .gate
                    .decision(&cx.session, cx.turn)
                    .is_some_and(|d| plan.depth() < d.depth)
                {
                    content.push_str("; this turn needs 2 to 12 steps: call plan again with steps before changing anything");
                } else if !changed {
                    content.push_str("; proceed with the change now, do not call plan again unless the work changes");
                }
                if changed {
                    content.push_str("; earlier changes are done: make only the remaining changes, or reply to the user if none remain");
                }
            }
            let mut out = ToolOutput::ok(content);
            if gate_round && plan.task_count > 0 {
                out = out.with_end_run();
            }
            out.events.push(Event::Plan {
                tasks: plan.task_count,
                understanding: plan.summary,
                steps: plan.steps,
                revision: plan.revision,
            });
            out
        })
    }
}
