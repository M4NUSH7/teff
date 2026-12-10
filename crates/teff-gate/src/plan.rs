use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub understanding: String,
    pub tasks: Vec<TaskPlan>,
    /// Decisions the plan records, drafted as ADRs (22/02).
    #[serde(default)]
    pub decisions: Vec<DecisionDraft>,
}

/// One plan decision, written as a proposed ADR.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionDraft {
    pub title: String,
    pub context: String,
    pub decision: String,
    pub consequences: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPlan {
    pub id: String,
    pub title: String,
    pub steps: Vec<String>,
    pub write_set: Vec<String>,
    // [SOT:gate:task-commands] Exact shell commands the task runs besides its verification.
    #[serde(default)]
    pub commands: Vec<String>,
    pub verification: Vec<String>,
    pub requirements: Vec<String>,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    pub new_dependencies: Vec<String>,
    pub est_lines: u32,
    /// Task ids this task builds on; waves order by them (22/01).
    #[serde(default)]
    pub after: Vec<String>,
}

/// What is wrong with the `after` ids of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AfterError {
    Unknown { task: String, after: String },
    /// Task ids in order, the first repeated at the end.
    Cycle(Vec<String>),
}

/// Task indexes in dependency layers by `after`: a task sits one layer past its deepest `after`.
pub fn layers(plan: &Plan) -> Result<Vec<Vec<usize>>, AfterError> {
    let ids: Vec<&str> = plan.tasks.iter().map(|t| t.id.as_str()).collect();
    let mut deps: Vec<Vec<usize>> = Vec::with_capacity(ids.len());
    for task in &plan.tasks {
        let mut row = Vec::new();
        for after in &task.after {
            let Some(at) = ids.iter().position(|id| id == after) else {
                return Err(AfterError::Unknown { task: task.id.clone(), after: after.clone() });
            };
            row.push(at);
        }
        deps.push(row);
    }
    let mut level: Vec<Option<usize>> = vec![None; ids.len()];
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut placed = 0;
    while placed < ids.len() {
        let ready: Vec<usize> = (0..ids.len())
            .filter(|i| level[*i].is_none() && deps[*i].iter().all(|d| level[*d].is_some()))
            .collect();
        if ready.is_empty() {
            let mut at = (0..ids.len()).find(|i| level[*i].is_none()).unwrap_or(0);
            let mut path = vec![at];
            loop {
                at = deps[at].iter().copied().find(|d| level[*d].is_none()).unwrap_or(at);
                if let Some(seen) = path.iter().position(|p| *p == at) {
                    let mut ring: Vec<String> = path[seen..].iter().map(|i| ids[*i].to_string()).collect();
                    ring.push(ids[at].to_string());
                    return Err(AfterError::Cycle(ring));
                }
                path.push(at);
            }
        }
        for i in &ready {
            level[*i] = Some(out.len());
        }
        placed += ready.len();
        out.push(ready);
    }
    Ok(out)
}

/// Match project-relative files or directories, after folding lexical dot components.
pub fn inside(path: &str, set: &[String]) -> bool {
    fn normal(path: &str) -> Option<String> {
        let path = path.replace('\\', "/");
        if path.starts_with('/') || path.contains(':') {
            return None;
        }
        let mut parts = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                _ => parts.push(part),
            }
        }
        let joined = parts.join("/");
        Some(if cfg!(windows) {
            joined.to_lowercase()
        } else {
            joined
        })
    }
    let Some(path) = normal(path) else {
        return false;
    };
    set.iter().any(|entry| {
        let directory = entry.ends_with(['/', '\\']);
        normal(entry).is_some_and(|entry| {
            if directory {
                path.starts_with(&format!("{entry}/"))
            } else {
                path == entry
            }
        })
    })
}
