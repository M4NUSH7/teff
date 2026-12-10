//! The task list of the `plan` tool: its schema, its validation and its parsing.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};
use teff_gate::plan::{AfterError, Plan, TaskPlan, layers};

use crate::plan_gate::TasksExt;

/// What the `plan` tool takes as `tasks`.
pub struct Tasks;

#[derive(Deserialize)]
struct TaskIn {
    id: String,
    title: String,
    steps: Vec<String>,
    write_set: Vec<String>,
    #[serde(default)]
    commands: Vec<String>,
    verification: Vec<String>,
    #[serde(default)]
    requirements: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    symbols: Vec<String>,
    #[serde(default)]
    new_dependencies: Vec<String>,
    #[serde(default)]
    est_lines: u32,
    #[serde(default)]
    after: Vec<String>,
}

/// The tasks of a `plan` call, ids `T1..` unique and titles set.
pub fn parse_tasks(value: &Value) -> Result<Vec<TaskPlan>, String> {
    let tasks: Vec<TaskIn> = serde_json::from_value(value.clone()).map_err(|e| format!("tasks: {e}"))?;
    if tasks.is_empty() {
        return Err("tasks must list at least one task".into());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(tasks.len());
    for t in tasks {
        let numbered = t.id.strip_prefix('T').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !numbered {
            return Err(format!("task id `{}` must look like T1, T2, ...", t.id));
        }
        if !seen.insert(t.id.clone()) {
            return Err(format!("task id `{}` is used twice", t.id));
        }
        if t.title.trim().is_empty() {
            return Err(format!("task {} needs a title", t.id));
        }
        out.push(TaskPlan {
            after: t.after,
            id: t.id,
            title: t.title,
            steps: t.steps,
            write_set: t.write_set,
            commands: t.commands.into_iter().filter(|c| !c.trim().is_empty()).collect(),
            verification: t.verification,
            requirements: t.requirements,
            files: t.files,
            symbols: t.symbols,
            new_dependencies: t.new_dependencies,
            est_lines: t.est_lines,
        });
    }
    let plan = Plan { tasks: out, ..Default::default() };
    match layers(&plan) {
        Ok(_) => Ok(plan.tasks),
        Err(AfterError::Unknown { task, after }) => Err(format!("task {task} names unknown task {after} in after")),
        Err(AfterError::Cycle(ring)) => Err(format!("tasks form a cycle through after: {}", ring.join(" -> "))),
    }
}

fn strings(description: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": description})
}

impl TasksExt for Tasks {
    fn schema(&self) -> Value {
        json!({
            "type": "array",
            "minItems": 1,
            "description": "The work as tasks, run in order. Give each task a write_set and verification commands.",
            "items": {"type": "object", "required": ["id", "title", "steps", "write_set", "verification"], "properties": {
                "id": {"type": "string", "pattern": "^T[0-9]+$", "description": "T1, T2, ..."},
                "title": {"type": "string"},
                "steps": strings("What to do, in order."),
                "write_set": strings("Project-relative files, or folders ending in /, the task may change. May be empty only when the task has commands."),
                "commands": strings("Exact shell commands the harness runs, in order, after this task's edits. Do not run them yourself. List any file a command changes in write_set."),
                "verification": strings("Commands that pass once this task alone is finished, before later tasks run. Put a check of the whole work on the last task."),
                "requirements": strings("What must be true when the task is done."),
                "files": strings("Existing files the task reads or changes."),
                "symbols": strings("Existing names the task relies on."),
                "new_dependencies": strings("name@version of each new dependency."),
                "est_lines": {"type": "integer", "minimum": 0, "description": "Estimated lines changed."},
                "after": strings("Ids of the tasks this one builds on; every id must be a task of this plan and the ids must form no cycle. Tasks with no after run first; waves group the rest by it.")
            }}
        })
    }

    fn validate(&self, tasks: &Value) -> Result<u32, String> {
        parse_tasks(tasks).map(|t| t.len() as u32)
    }
}
