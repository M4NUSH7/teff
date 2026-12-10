use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bench_live::{BenchError, load_tasks};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    SetupFailed,
    SessionNotStarted,
    TurnTimeout,
    TurnError,
    SessionEnded,
    ShutdownTimeout,
    CheckNotRun,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SetupFailed => "setup failed",
            Self::SessionNotStarted => "session not started",
            Self::TurnTimeout => "turn timeout",
            Self::TurnError => "turn error",
            Self::SessionEnded => "session ended early",
            Self::ShutdownTimeout => "shutdown timeout",
            Self::CheckNotRun => "check not run",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Passed,
    Failed,
    Unscored(Reason),
}

impl Outcome {
    pub fn is_scored(self) -> bool {
        !matches!(self, Self::Unscored(_))
    }

    pub fn label(self) -> String {
        match self {
            Self::Passed => "passed".into(),
            Self::Failed => "failed".into(),
            Self::Unscored(reason) => format!("unscored: {}", reason.as_str()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckResult {
    Passed,
    Failed,
    NotRun,
}

#[derive(Clone, Debug, Default)]
pub struct RunFacts {
    pub setup_failed: bool,
    pub session_started: bool,
    pub timed_out: bool,
    pub turn_error: bool,
    pub shutdown_timed_out: bool,
    pub turn_ended: bool,
    pub check: Option<CheckResult>,
}

// [SOT:bench:outcome] Classify the first reason a run could not reach a verdict.
pub fn classify(f: &RunFacts) -> Outcome {
    let reason = if f.setup_failed {
        Reason::SetupFailed
    } else if !f.session_started {
        Reason::SessionNotStarted
    } else if f.timed_out {
        Reason::TurnTimeout
    } else if f.turn_error {
        Reason::TurnError
    } else if f.shutdown_timed_out {
        Reason::ShutdownTimeout
    } else if !f.turn_ended {
        Reason::SessionEnded
    } else {
        return match f.check {
            Some(CheckResult::Passed) => Outcome::Passed,
            Some(CheckResult::Failed) => Outcome::Failed,
            None | Some(CheckResult::NotRun) => Outcome::Unscored(Reason::CheckNotRun),
        };
    };
    Outcome::Unscored(reason)
}

fn hash_part(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn project_files(root: &Path, relative: &Path, depth: usize, files: &mut Vec<(String, PathBuf)>) -> Result<(), BenchError> {
    if depth > 64 {
        return Err(BenchError::Invalid("project nesting exceeds 64 folders".into()));
    }
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" || name == ".env" || name.to_string_lossy().starts_with(".env.") {
            continue;
        }
        let kind = entry.file_type()?;
        let path = relative.join(name);
        if kind.is_symlink() {
            return Err(BenchError::Invalid(format!("fixture contains a symbolic link: {}", entry.path().display())));
        } else if kind.is_dir() {
            project_files(root, &path, depth + 1, files)?;
        } else if kind.is_file() {
            let name = path.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            files.push((name, entry.path()));
        }
    }
    Ok(())
}

// [SOT:bench:revision] Hash task declarations and the fixture files they reference.
pub fn task_set_revision(tasks_dir: &Path) -> Result<String, BenchError> {
    let tasks = load_tasks(tasks_dir)?;
    let mut paths = fs::read_dir(tasks_dir)?.map(|e| e.map(|e| e.path())).collect::<Result<Vec<_>, _>>()?;
    paths.retain(|p| p.extension().is_some_and(|e| e == "toml"));
    paths.sort();
    let mut hash = Sha256::new();
    for path in paths {
        let name = path.file_name().expect("directory entry has a name").to_string_lossy();
        hash_part(&mut hash, name.as_bytes());
        hash_part(&mut hash, &fs::read(&path)?);
    }
    let projects = tasks_dir.parent().ok_or_else(|| BenchError::Invalid("tasks folder needs a parent".into()))?.join("projects");
    for project in tasks.iter().map(|t| &t.project).collect::<BTreeSet<_>>() {
        let relative = Path::new(project);
        if relative.as_os_str().is_empty() || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(BenchError::Invalid(format!("invalid project: {project}")));
        }
        let root = projects.join(relative);
        let kind = fs::symlink_metadata(&root).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                BenchError::Invalid(format!("missing project folder: {}", root.display()))
            } else {
                BenchError::Io(e)
            }
        })?;
        if kind.is_symlink() || !kind.is_dir() {
            return Err(BenchError::Invalid(format!("project must be a folder without symbolic links: {}", root.display())));
        }
        let mut files = Vec::new();
        project_files(&root, Path::new(""), 0, &mut files)?;
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, path) in files {
            hash_part(&mut hash, name.as_bytes());
            hash_part(&mut hash, &fs::read(path)?);
        }
    }
    let revision: String = hash.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect();
    Ok(format!("ts1-{revision}"))
}
