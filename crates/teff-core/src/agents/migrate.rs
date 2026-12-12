//! `teff agents migrate`: one agent file per `[agents.name]` table, loaded back and compared before the table goes.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde_json::Value;
use toml_edit::{DocumentMut, Item};

use super::files::{self, AgentScope};
use super::resolve::default_returns;
use super::{AgentDef, Base, trust as pin};
use crate::config::{AGENT_SURFACE, read_optional, to_json};

/// The lines to print and the exit code: 0 when every table moved or none existed, 1 when any was kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

#[derive(Default)]
struct Tally {
    lines: Vec<String>,
    migrated: usize,
    kept: usize,
    failed: bool,
}

impl Tally {
    fn keep(&mut self, line: String) {
        self.kept += 1;
        self.lines.push(line);
    }

    fn fail(&mut self, path: &Path, cause: impl std::fmt::Display) {
        self.failed = true;
        self.lines.push(format!("{}: {cause}", path.display()));
    }
}

/// A table that moved: its name, the file it is in now, and whether that file needs the trust pin.
struct Moved {
    name: String,
    file: String,
    target: String,
    needs_pin: bool,
}

// [SOT:agents:migrate] Writes each table as a file, proves it by loading it back, then removes the table.
pub fn run(home_root: &Path, project_root: &Path, dry_run: bool) -> Report {
    let mut tally = Tally::default();
    let global = home_root.join("workflow.toml");
    let project = project_root.join(".teff").join("workflow.toml");
    migrate_file(&global, &home_root.join("agents"), AgentScope::Global, dry_run, &mut tally);
    // A project rooted at the global folder's parent has one file, not two.
    if project != global {
        migrate_file(&project, &pin::project_dir(project_root), AgentScope::Project, dry_run, &mut tally);
    }
    let code = i32::from(tally.kept > 0 || tally.failed);
    if tally.migrated + tally.kept > 0 {
        tally.lines.push(format!("{} migrated, {} kept", tally.migrated, tally.kept));
    } else if !tally.failed {
        tally.lines.push("nothing to migrate".into());
    }
    Report { lines: tally.lines, code }
}

/// Moves the tables of one workflow file into `dir`, then rewrites the file without the ones that moved.
fn migrate_file(workflow: &Path, dir: &Path, scope: AgentScope, dry_run: bool, tally: &mut Tally) {
    let text = match read_optional(workflow) {
        Ok(Some(text)) => text,
        Ok(None) => return,
        Err(e) => return tally.fail(workflow, e),
    };
    let (mut doc, parsed) = match (text.parse::<DocumentMut>(), text.parse::<toml::Table>()) {
        (Ok(doc), Ok(parsed)) => (doc, parsed),
        (Err(e), _) => return tally.fail(workflow, e),
        (_, Err(e)) => return tally.fail(workflow, e),
    };
    let Some(agents) = doc.get("agents").and_then(Item::as_table_like) else { return };

    let mut moved = Vec::new();
    for (name, item) in agents.iter() {
        let Some(table) = item.as_table_like() else { continue };
        if matches!(name, "judge" | "default") {
            continue;
        }
        let Some(values) = parsed.get("agents").and_then(|a| a.get(name)).and_then(toml::Value::as_table) else { continue };
        match move_table(name, table, &to_json(values), dir, scope, dry_run) {
            Ok(done) => moved.push(done),
            Err(line) => tally.keep(line),
        }
    }
    if moved.is_empty() {
        return;
    }

    if !dry_run {
        if let Some(agents) = doc.get_mut("agents").and_then(Item::as_table_like_mut) {
            for done in &moved {
                agents.remove(&done.name);
            }
        }
        if let Err(e) = replace(workflow, &doc.to_string()) {
            tally.fail(workflow, &e);
            for done in moved {
                tally.keep(format!("agents.{}: {} was not rewritten; table kept", done.name, workflow.display()));
            }
            return;
        }
    }

    let verb = if dry_run { "would migrate" } else { "migrated" };
    for done in moved {
        tally.migrated += 1;
        tally.lines.push(format!("{verb} agents.{} -> {}", done.name, done.target));
        if done.needs_pin {
            tally.lines.push(format!(".teff/agents/{} needs approval: run `teff agents trust`", done.file));
        }
    }
}

/// Writes beside the file and renames over it, so a failed write never leaves a cut file.
fn replace(path: &Path, content: &str) -> std::io::Result<()> {
    let tmp = path.with_file_name(".workflow.toml.tmp");
    let done = fs::write(&tmp, content).and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        // The first error is the one to report.
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// Writes one table as its agent file; the error is the line that says why the table is kept.
fn move_table(
    name: &str,
    table: &dyn toml_edit::TableLike,
    values: &Value,
    dir: &Path,
    scope: AgentScope,
    dry_run: bool,
) -> Result<Moved, String> {
    let own = Base::parse(name);
    let base = match values.get("base") {
        Some(said) => said.as_str().and_then(Base::parse),
        None => own,
    }
    .ok_or_else(|| format!("agents.{name}: no base; table kept"))?;

    for (key, _) in table.iter() {
        if matches!(key, "may_spawn" | "id_prefix") {
            return Err(format!("agents.{name}.{key} has no agent-file key; table kept"));
        }
        if !is_def_key(key) {
            return Err(format!("agents.{name}.{key} is not an agent key; table kept"));
        }
        // On a built-in these are role settings that the main loop and other agents of the base read.
        if own.is_some() && (key == "mcp" || (key == "models" && own != Some(Base::Explore))) {
            return Err(format!("agents.{name}.{key} is a setting other agents inherit; table kept"));
        }
    }

    let mut wanted: AgentDef = serde_json::from_value(values.clone()).map_err(|e| format!("agents.{name}: {e}; table kept"))?;
    wanted.base = None;
    wanted.returns.get_or_insert_with(|| default_returns(base));
    wanted.slash.get_or_insert(false);
    wanted.spawnable.get_or_insert(true);

    let mut new_file = DocumentMut::new();
    let mut needs_pin = false;
    for (key, item) in table.iter() {
        let file_key = match key {
            "prompt" => "prompt_file",
            "base" | "returns" | "slash" | "spawnable" | "prompt_text" => continue,
            other => other,
        };
        needs_pin |= scope == AgentScope::Project && (AGENT_SURFACE.contains(&file_key) || matches!(file_key, "prompt_file" | "read"));
        new_file.insert(file_key, bare(item));
    }
    let content = new_file.to_string();

    let file = format!("{}.{name}.toml", base.name());
    let path = dir.join(&file);
    let shown = path.display().to_string();
    let other_content = || format!("{shown} exists with other content; table kept");
    let exists = match fs::read_to_string(&path) {
        Ok(found) if found == content => true,
        Ok(_) => return Err(other_content()),
        Err(e) if e.kind() == ErrorKind::InvalidData => return Err(other_content()),
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(format!("{shown}: {e}; table kept")),
    };

    // The text is proved before it is written, and read back after.
    compare(name, &path, &content, scope, &wanted)?;
    if !dry_run && !exists {
        write_new(&path, &content).map_err(|e| format!("{shown}: {e}; table kept"))?;
    }
    Ok(Moved { name: name.to_string(), file, target: shown, needs_pin })
}

/// Loads `text` as the agent file at `path` and compares it with the table's definition field by field.
fn compare(name: &str, path: &Path, text: &str, scope: AgentScope, wanted: &AgentDef) -> Result<(), String> {
    let loaded = files::parse_file(path, text, scope).map_err(|e| format!("agents.{name}: {}; table kept", e.message))?;
    if loaded.def == *wanted {
        return Ok(());
    }
    let (want, got) = (to_json(wanted), to_json(&loaded.def));
    let key = [&want, &got]
        .into_iter()
        .filter_map(Value::as_object)
        .flat_map(|o| o.keys())
        .find(|k| want.get(k.as_str()) != got.get(k.as_str()));
    Err(match key {
        Some(key) => format!("agents.{name}.{key} differs after migration; table kept"),
        None => format!("agents.{name}: the file differs after migration; table kept"),
    })
}

/// Creates the file, never over an existing one, and removes it again when it does not read back as written.
fn write_new(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let proved = file.write_all(content.as_bytes()).and_then(|()| fs::read_to_string(path)).and_then(|back| {
        if back == content { Ok(()) } else { Err(std::io::Error::other("the file does not read back as written")) }
    });
    if proved.is_err() {
        drop(file);
        fs::remove_file(path)?;
    }
    proved
}

/// Whether `AgentDef` has a field of this name; serde's own error does not name the key.
fn is_def_key(key: &str) -> bool {
    matches!(
        key,
        "base" | "description" | "models" | "effort" | "prompt" | "skills" | "tools" | "read" | "write" | "exec"
            | "network" | "mcp" | "max_turns" | "budget_usd" | "budget_tokens" | "deviation" | "may_spawn"
            | "id_prefix" | "returns" | "slash" | "spawnable" | "prompt_text"
    )
}

/// The item without the comments of the old table.
fn bare(item: &Item) -> Item {
    let mut item = item.clone();
    match &mut item {
        Item::Value(value) => {
            if let Some(array) = value.as_array_mut() {
                array.fmt();
            }
            value.decor_mut().clear();
        }
        Item::Table(table) => {
            table.decor_mut().clear();
            for (mut key, child) in table.iter_mut() {
                key.leaf_decor_mut().clear();
                *child = bare(child);
            }
        }
        _ => {}
    }
    item
}
