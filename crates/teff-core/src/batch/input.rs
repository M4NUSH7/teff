//! The task file of `/batch run`: tasks separated by `---` lines, an optional `@shared` prefix.

pub const MAX_FILE_BYTES: usize = 1 << 20;
pub const MAX_TASKS: usize = 100;
pub const MAX_TASK_CHARS: usize = 50_000;
pub const TITLE_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFile {
    pub shared: Option<String>,
    pub tasks: Vec<String>,
}

fn is_separator(line: &str) -> bool {
    line.trim_end() == "---"
}

/// Splits `text` into the shared prefix and the tasks; an error is the line to show.
pub fn parse_tasks(text: &str) -> Result<TaskFile, String> {
    if text.len() > MAX_FILE_BYTES {
        return Err(format!("the file is over {} MiB", MAX_FILE_BYTES >> 20));
    }
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    for line in text.lines() {
        if is_separator(line) {
            blocks.push(Vec::new());
        } else if let Some(block) = blocks.last_mut() {
            block.push(line);
        }
    }
    let mut shared = None;
    let mut rest = blocks.into_iter();
    let mut first = rest.next().unwrap_or_default();
    if first.first().is_some_and(|l| l.trim_end() == "@shared") {
        first.remove(0);
        let prefix = first.join("\n").trim().to_string();
        shared = (!prefix.is_empty()).then_some(prefix);
        first = Vec::new();
    }
    let mut tasks = Vec::new();
    for block in std::iter::once(first).chain(rest) {
        let task = block.join("\n").trim().to_string();
        if !task.is_empty() {
            tasks.push(task);
        }
    }
    if tasks.is_empty() {
        return Err("the file holds no tasks".into());
    }
    if tasks.len() > MAX_TASKS {
        return Err(format!("the file holds {} tasks; the limit is {MAX_TASKS}", tasks.len()));
    }
    if let Some(at) = tasks.iter().position(|t| t.chars().count() > MAX_TASK_CHARS) {
        return Err(format!("task {} is over {MAX_TASK_CHARS} characters", at + 1));
    }
    Ok(TaskFile { shared, tasks })
}

/// The first non-empty line of a task, cut to 80 characters.
pub fn title(task: &str) -> String {
    task.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .chars()
        .take(TITLE_CHARS)
        .collect()
}
