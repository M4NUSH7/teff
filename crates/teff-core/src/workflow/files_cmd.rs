//! `teff workflow new` and `teff workflow check`: write a workflow file that extends a base, and validate workflow files.

use std::path::{Path, PathBuf};

use crate::config::schema::presets;
use crate::config::workflow_file::{self, FileProblem};
use crate::workflow::stages;

/// What a workflow name looks like, for messages.
const NAME_RULE: &str = "[a-z][a-z0-9-]{0,31}";

/// The lines to print and the exit code: 0 when it worked, 1 when it refused or found a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

// [SOT:cmd:workflow] `new` writes `extends` only; `check` names file, line, key, the value found and what is accepted.
pub fn new(name: &str, from: &str, global: bool, home_root: &Path, project_root: &Path) -> Report {
    if !fits(name) {
        return refused(format!("{name}: a workflow name is {NAME_RULE}"));
    }
    if presets::names().iter().any(|known| *known == name) {
        return refused(format!("{name} is a shipped workflow; pick another name"));
    }
    if let Err(problems) = workflow_file::chain(from, home_root, project_root) {
        let lines = problems.iter().map(ToString::to_string).collect();
        return Report { lines, code: 1 };
    }
    let dir = if global { home_root.join("workflows") } else { project_root.join(".teff").join("workflows") };
    let path = dir.join(format!("{name}.toml"));
    if path.exists() {
        return refused(format!("{} exists; pick another name or remove it", path.display()));
    }
    let text = format!(
        "# {name}: extends {from}. A key set here replaces the base's value; `teff workflow show` lists every value and its layer.\nextends = \"{from}\"\n"
    );
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, text)) {
        return refused(format!("{}: {e}", path.display()));
    }
    let next = format!("to use it: set preset = \"{name}\" in workflow.toml, or choose it in /workflow");
    Report { lines: vec![format!("wrote {}", path.display()), next], code: 0 }
}

/// Checks `file`, or every workflow file of the project folder then the global folder when none is given.
pub fn check(file: Option<&Path>, home_root: &Path, project_root: &Path) -> Report {
    let files = match file {
        Some(path) => vec![path.to_path_buf()],
        None => {
            let mut found = toml_files(&project_root.join(".teff").join("workflows"));
            found.extend(toml_files(&home_root.join("workflows")));
            found
        }
    };
    if files.is_empty() {
        return Report { lines: vec!["no workflow files; nothing to check".to_string()], code: 0 };
    }
    let mut lines: Vec<String> = Vec::new();
    let mut problems = 0usize;
    let mut bad_files = 0usize;
    let mut agent = false;
    for path in &files {
        if !path.exists() {
            lines.push(format!("{}: no such file", path.display()));
            problems += 1;
            bad_files += 1;
            continue;
        }
        let found = problems_in(path, home_root, project_root, &mut agent);
        if found.is_empty() {
            lines.push(format!("{}: ok", path.display()));
        } else {
            problems += found.len();
            bad_files += 1;
            lines.extend(found.iter().map(ToString::to_string));
        }
    }
    if problems > 0 {
        lines.push(format!("{problems} problem(s) in {bad_files} file(s)"));
    }
    if agent {
        lines.push("agent names are checked when the workflow loads".to_string());
    }
    Report { lines, code: if problems > 0 { 1 } else { 0 } }
}

/// The problems of one file: its keys and `extends` chain, then its `[[stage]]` entries at their header line.
fn problems_in(path: &Path, home_root: &Path, project_root: &Path, agent: &mut bool) -> Vec<FileProblem> {
    let mut found = workflow_file::check(path, home_root, project_root);
    if found.iter().any(|problem| problem.key == "(syntax)") {
        return found;
    }
    let Ok(text) = std::fs::read_to_string(path) else { return found };
    let Ok(doc) = toml_edit::Document::parse(text.as_str()) else { return found };
    let Ok(table) = toml::from_str::<toml::Table>(text.as_str()) else { return found };
    let entries = entries_of(&table);
    *agent |= entries.iter().any(|entry| entry.contains_key("agent"));
    let tables = doc.as_table().get("stage").and_then(toml_edit::Item::as_array_of_tables);
    for problem in stages::validate_entries(&entries) {
        let line = tables
            .and_then(|all| all.get(problem.index))
            .and_then(|entry| entry.span())
            .map_or(1, |range| line_at(&text, range.start));
        found.push(FileProblem {
            file: path.to_path_buf(),
            line,
            key: format!("stage.{}", problem.key),
            found: problem.found,
            accepted: problem.accepted,
        });
    }
    found
}

/// The `[[stage]]` entries of a parsed file; a `stage` that is not a list of tables has none.
fn entries_of(table: &toml::Table) -> Vec<toml::Table> {
    table
        .get("stage")
        .and_then(toml::Value::as_array)
        .and_then(|items| items.iter().map(|item| item.as_table().cloned()).collect::<Option<Vec<toml::Table>>>())
        .unwrap_or_default()
}

/// The `*.toml` paths of `dir`, sorted; a missing folder has none.
fn toml_files(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    found.sort();
    found
}

/// Whether `name` is a workflow name: `[a-z][a-z0-9-]{0,31}`.
fn fits(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// The 1-based line of a byte offset of `text`.
fn line_at(text: &str, offset: usize) -> usize {
    text.get(..offset).map_or(1, |before| before.matches('\n').count() + 1)
}

fn refused(line: String) -> Report {
    Report { lines: vec![line], code: 1 }
}