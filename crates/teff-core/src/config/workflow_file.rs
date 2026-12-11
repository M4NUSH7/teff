//! Workflow files: `<project>/.teff/workflows/<name>.toml`, `<home>/workflows/<name>.toml` and the shipped presets,
//! one `extends` chain merged base first. Every problem names file, line, key, the value found and what is accepted.

use std::fmt;
use std::path::{Path, PathBuf};

use super::schema::presets::Preset;

/// Where a workflow file came from; a project file needs approval for its trusted keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOrigin {
    Shipped,
    Global,
    Project,
}

/// One parsed workflow file: tables of registry keys written without the `workflow.` prefix, a `[config]` table
/// of `config.toml` keys, and its `[[hooks]]` entries under `config.hooks`.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowFile {
    pub name: String,
    pub origin: FileOrigin,
    pub path: PathBuf,
    pub extends: Option<String>,
    pub workflow: toml::Table,
    pub config: toml::Table,
}

/// One thing wrong in a workflow file; `Display` is `{file}:{line}: {key}: found {found}; accepted {accepted}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProblem {
    pub file: PathBuf,
    pub line: usize,
    pub key: String,
    pub found: String,
    pub accepted: String,
}

impl fmt::Display for FileProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}: found {}; accepted {}", self.file.display(), self.line, self.key, self.found, self.accepted)
    }
}

// [SOT:workflow:file] Reads one workflow file and checks every key against the registry.
pub fn parse(name: &str, origin: FileOrigin, path: &Path, text: &str) -> Result<WorkflowFile, Vec<FileProblem>> {
    let _ = (name, origin, path, text);
    unimplemented!()
}

/// The files `name` resolves to, base first: the project folder, then `home_root/workflows`, then the shipped preset.
pub fn chain(name: &str, home_root: &Path, project_root: &Path) -> Result<Vec<WorkflowFile>, Vec<FileProblem>> {
    let _ = (name, home_root, project_root);
    unimplemented!()
}

/// The chain merged base first: a child's scalar or array replaces the base's; the preset is named for the leaf.
pub fn merged(chain: &[WorkflowFile]) -> Preset {
    let _ = chain;
    unimplemented!()
}

/// The problems of the file at `path` and of the files it extends.
pub fn check(path: &Path, home_root: &Path, project_root: &Path) -> Vec<FileProblem> {
    let _ = (path, home_root, project_root);
    unimplemented!()
}

/// Shipped names, then global files, then project files, without repeats.
pub fn names(home_root: &Path, project_root: &Path) -> Vec<String> {
    let _ = (home_root, project_root);
    unimplemented!()
}
