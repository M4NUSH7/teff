//! The plan of a `Large` run as a Markdown checklist under `<root>/.teff/plans/<session>.md`.

use std::path::{Path, PathBuf};

use teff_gate::plan::Plan;

use super::types::Milestone;

/// A value on one line; leading space goes because `parse` drops it.
fn one_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim_start().to_string()
}

/// One milestone per task; commands are `commands` then `verification`, without duplicates.
pub fn from_plan(plan: &Plan) -> Vec<Milestone> {
    plan.tasks
        .iter()
        .map(|task| {
            let mut commands: Vec<String> = Vec::new();
            for command in task.commands.iter().chain(task.verification.iter()) {
                let command = one_line(command);
                if !commands.contains(&command) {
                    commands.push(command);
                }
            }
            Milestone {
                id: task.id.clone(),
                title: task.title.clone(),
                goal: one_line(task.steps.first().unwrap_or(&task.title)),
                write_set: task.write_set.iter().map(|path| one_line(path).trim_end().to_string()).collect(),
                commands,
                done: false,
            }
        })
        .collect()
}

// [SOT:kernel:plan-file] `# Plan`, then `- [ ] <id> <title>` with `goal:`, `write:` and `check:` lines.
pub fn render(milestones: &[Milestone]) -> String {
    let mut out = String::from("# Plan\n");
    for milestone in milestones {
        let mark = if milestone.done { "x" } else { " " };
        out.push_str(&format!("- [{mark}] {} {}\n", milestone.id, milestone.title));
        out.push_str(&format!("  goal: {}\n", milestone.goal));
        out.push_str(&format!("  write: {}\n", milestone.write_set.join(", ")));
        for command in &milestone.commands {
            out.push_str(&format!("  check: {command}\n"));
        }
    }
    out
}

// [SOT:kernel:plan-file] Reads exactly what `render` writes; a bad line or a repeated id is an `Err` naming the line.
pub fn parse(text: &str) -> Result<Vec<Milestone>, String> {
    let mut out: Vec<Milestone> = Vec::new();
    for (index, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let number = index + 1;
        if let Some(body) = line.strip_prefix("- [ ] ").or_else(|| line.strip_prefix("- [x] ")) {
            let done = line.starts_with("- [x] ");
            let (id, title) = body.split_once(' ').unwrap_or((body, ""));
            if id.is_empty() {
                return Err(format!("line {number}: a milestone needs an id"));
            }
            if out.iter().any(|milestone| milestone.id == id) {
                return Err(format!("line {number}: duplicate milestone {id}"));
            }
            out.push(Milestone {
                id: id.to_string(),
                title: title.to_string(),
                goal: String::new(),
                write_set: Vec::new(),
                commands: Vec::new(),
                done,
            });
            continue;
        }
        if line.starts_with("- [") {
            return Err(format!("line {number}: a milestone needs an id"));
        }
        if line.starts_with(' ') && !line.trim().is_empty() {
            let Some(milestone) = out.last_mut() else { continue };
            let trimmed = line.trim_start();
            if let Some(value) = trimmed.strip_prefix("goal:") {
                milestone.goal = value.trim_start().to_string();
            } else if let Some(value) = trimmed.strip_prefix("write:") {
                milestone.write_set = if value.trim().is_empty() {
                    Vec::new()
                } else {
                    value.split(',').map(|part| part.trim().to_string()).collect()
                };
            } else if let Some(value) = trimmed.strip_prefix("check:") {
                milestone.commands.push(value.trim_start().to_string());
            }
        }
    }
    Ok(out)
}

// [SOT:kernel:plan-file] Changes `[ ]` to `[x]` on one line and no other byte.
pub fn tick(text: &str, id: &str) -> Result<String, String> {
    let mut found = false;
    let mut out = String::with_capacity(text.len());
    for chunk in text.split_inclusive('\n') {
        let bare = chunk.trim_end_matches(['\r', '\n']);
        let line_id = bare
            .strip_prefix("- [ ] ")
            .or_else(|| bare.strip_prefix("- [x] "))
            .and_then(|body| body.split(' ').next());
        if !found && line_id == Some(id) {
            found = true;
            if bare.starts_with("- [ ] ") {
                out.push_str(&chunk.replacen("[ ]", "[x]", 1));
                continue;
            }
        }
        out.push_str(chunk);
    }
    if !found {
        return Err(format!("no milestone {id}"));
    }
    Ok(out)
}

/// Writes the rendered plan to `<root>/.teff/plans/<session>.md` through a temp file and returns the path.
pub fn write(root: &Path, session: &str, milestones: &[Milestone]) -> Result<PathBuf, String> {
    if session.is_empty() || session.contains(['/', '\\']) || session.contains("..") {
        return Err(format!("bad session id `{session}`"));
    }
    let dir = root.join(".teff").join("plans");
    let path = dir.join(format!("{session}.md"));
    let temp = dir.join(format!("{session}.md.tmp"));
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&temp, render(milestones)))
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("write {}: {e}", path.display())
        })?;
    Ok(path)
}

/// The milestones of a plan file.
pub fn read(path: &Path) -> Result<Vec<Milestone>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    parse(&text)
}
