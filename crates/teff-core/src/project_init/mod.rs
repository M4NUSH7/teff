//! `teff init-teff`: the files that set a project up, planned and applied without overwriting.

mod files;

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::config::{self, Settings};

pub use files::{teff_md, workflow_json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    TeffMd,
    WorkflowJson,
    ConfigToml,
    SotToml,
    BldReadme,
    BldTemplate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAction {
    Create { text: String },
    /// The file exists.
    Keep,
}

#[derive(Clone, Debug)]
pub struct PlannedFile {
    pub kind: FileKind,
    pub rel: &'static str,
    pub path: PathBuf,
    pub action: FileAction,
}

#[derive(Clone, Debug)]
pub struct InitPlan {
    pub root: PathBuf,
    pub files: Vec<PlannedFile>,
}

#[derive(Clone, Debug, Default)]
pub struct InitReport {
    pub lines: Vec<String>,
    pub wrote: usize,
    pub kept: usize,
}

// [SOT:init:project] The file set and writers of init-teff.
/// Plans the scaffold without writing: a present file is `Keep`, any other `Create`.
pub fn plan(root: &Path, project_name: &str, machine: &Settings) -> InitPlan {
    let checks = config::propose_checks(root);
    let permissions = &machine.config.permissions;
    let mut texts = vec![
        (FileKind::TeffMd, "TEFF.md", files::teff_md(project_name, &checks)),
        (
            FileKind::WorkflowJson,
            ".teff/workflow.json",
            files::workflow_json_with_git(&checks),
        ),
        (
            FileKind::ConfigToml,
            ".teff/config.toml",
            files::config_toml(permissions.mode, &permissions.deny),
        ),
        (FileKind::SotToml, ".teff/sot.toml", files::sot_toml()),
    ];
    texts.extend(files::bld_files());
    let files = texts
        .into_iter()
        .map(|(kind, rel, text)| {
            let path = rel.split('/').fold(root.to_path_buf(), |p, part| p.join(part));
            let action = if path.exists() {
                FileAction::Keep
            } else {
                FileAction::Create { text }
            };
            PlannedFile { kind, rel, path, action }
        })
        .collect();
    InitPlan { root: root.to_path_buf(), files }
}

/// Writes the `Create` files with create-new semantics; a file that appeared since `plan` is kept.
pub fn apply(plan: &InitPlan) -> Result<InitReport, String> {
    let mut report = InitReport::default();
    for file in &plan.files {
        let wrote = match &file.action {
            FileAction::Keep => false,
            FileAction::Create { text } => write_new(&file.path, text)?,
        };
        if wrote {
            report.wrote += 1;
            report.lines.push(format!("wrote {}", file.rel));
        } else {
            report.kept += 1;
            report.lines.push(format!("kept {} (it exists)", file.rel));
        }
    }
    Ok(report)
}

fn write_new(path: &Path, text: &str) -> Result<bool, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(format!("cannot write {}: {e}", path.display())),
    };
    file.write_all(text.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(true)
}
