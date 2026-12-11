//! The revert run: a test added with its code must fail on the milestone's base commit.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use teff_store::{ProjectRef, TeffHome};

use crate::engine::Turn;
use crate::git::runner::{Git, relative};
use crate::protocol::Role;
use crate::subagents::run_declared_at;

use super::evidence::{EvidenceRow, record};
use super::types::{KernelState, Milestone, RevertOutcome};

/// Tells apart the worktrees one session makes, including one of an earlier crash.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// The repository at `root`, or `None` when the folder holds no `.git`.
fn open(root: &Path) -> Option<Git> {
    let project = ProjectRef { id: String::new(), name: String::new(), root: root.to_path_buf(), is_git: root.join(".git").exists() };
    Git::open(root, &project)
}

/// A path whose folder or file name marks it as a test.
fn is_test_path(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    path.split(['/', '\\']).any(|part| matches!(part, "tests" | "test" | "__tests__"))
        || name.starts_with("test_")
        || ["_test.", ".test.", ".spec."].iter().any(|mark| name.contains(mark))
}

/// `<cache>/revert`, the folder the run's worktrees live in.
fn revert_dir(t: &Turn<'_>) -> Option<PathBuf> {
    let home = t.shared().folder.parent().and_then(Path::parent)?;
    Some(TeffHome::at(home).cache().join("revert"))
}

/// The session part of a worktree name; a character a path keeps is left alone.
fn slug(session: &str) -> String {
    session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect()
}

/// Copies each added test into the worktree at its own relative path.
fn copy_tests(root: &Path, worktree: &Path, tests: &[String]) -> Result<(), String> {
    for file in tests {
        if !relative(file) {
            return Err(format!("`{file}` is not a project-relative path"));
        }
        let target = worktree.join(file);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("cannot copy {file}: {e}"))?;
        }
        std::fs::copy(root.join(file), &target).map_err(|e| format!("cannot copy {file}: {e}"))?;
    }
    Ok(())
}

/// The test files added since `base`; an empty list when the folder is not a repository, `Err` on a git error.
pub async fn try_added_tests(root: &Path, base: &str) -> Result<Vec<String>, String> {
    let Some(git) = open(root) else { return Ok(Vec::new()) };
    let changed = git.changed_since(base).await.map_err(|e| format!("git status failed: {e}"))?;
    Ok(changed
        .into_iter()
        .filter(|(status, path)| *status == 'A' && is_test_path(path))
        .map(|(_, path)| path)
        .collect())
}

/// The test files added since `base`; an empty list when the folder is not a repository or git fails.
pub async fn added_tests(root: &Path, base: &str) -> Vec<String> {
    try_added_tests(root, base).await.unwrap_or_default()
}

/// `try_added_tests` without the paths that were untracked when the session's milestone began.
pub async fn try_added_tests_for(root: &Path, base: &str, session: &str) -> Result<Vec<String>, String> {
    let before = super::verify::load_untracked(root, session).unwrap_or_default();
    let mut tests = try_added_tests(root, base).await?;
    tests.retain(|path| !before.contains(path));
    Ok(tests)
}

/// `try_added_tests_for` with an empty list on a git error.
pub async fn added_tests_for(root: &Path, base: &str, session: &str) -> Vec<String> {
    try_added_tests_for(root, base, session).await.unwrap_or_default()
}

// [SOT:kernel:revert] Runs the first test command of the milestone on a detached worktree of `base` holding only the added tests.
pub async fn run(t: &Turn<'_>, st: &KernelState, milestone: &Milestone, base: &str, tests: &[String]) -> RevertOutcome {
    if tests.is_empty() {
        return RevertOutcome::Skipped("no test file was added since the base commit".into());
    }
    let root = t.shared().root.clone();
    let Some(git) = open(&root) else {
        return RevertOutcome::Skipped("the project is not a git repository".into());
    };
    let Some(command) = milestone.commands.iter().find(|c| c.to_ascii_lowercase().contains("test")) else {
        return RevertOutcome::Skipped("no acceptance command of the milestone runs a test".into());
    };
    let Some(dir) = revert_dir(t) else {
        return RevertOutcome::Skipped("the session folder has no home above it for the cache".into());
    };
    let command = command.trim().to_string();
    let dir = dir.join(format!("{}-{}", slug(&st.session), NEXT.fetch_add(1, Ordering::Relaxed)));
    let path = dir.to_string_lossy().into_owned();
    let _ = git.run_admin(&["worktree", "remove", "--force", &path]).await;
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    if let Some(parent) = dir.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return RevertOutcome::Skipped(format!("the revert cache folder cannot be made: {e}"));
    }
    if let Err(e) = git.detached_worktree(&dir, base).await {
        return RevertOutcome::Skipped(format!("the base commit cannot be checked out: {e}"));
    }
    let (outcome, row) = match copy_tests(&root, &dir, tests) {
        Err(why) => (RevertOutcome::Skipped(why), None),
        Ok(()) => {
            let done = run_declared_at(t, Role::Implementor, &milestone.id, std::slice::from_ref(&command), &HashSet::new(), dir.clone(), root.clone()).await;
            match (done.refused, done.ran.first()) {
                (Some(why), _) => (RevertOutcome::Skipped(why), None),
                (None, None) => (RevertOutcome::Skipped("the revert command did not run".into()), None),
                (None, Some(ran)) => {
                    let name = format!("{}#revert", milestone.id);
                    let row = EvidenceRow::from_output(&st.session, t.number(), Some(&name), &command, ran.exit_code, &ran.blob, 65536, None, ran.started_ms, ran.finished_ms);
                    let outcome = match ran.exit_code {
                        Some(0) => RevertOutcome::NotFailing { files: tests.to_vec() },
                        Some(_) => RevertOutcome::Failing,
                        None => {
                            let why = ran.run.first_error.clone().unwrap_or_else(|| "timeout or cancel".into());
                            RevertOutcome::Skipped(format!("the revert run gave no exit code: {why}"))
                        }
                    };
                    (outcome, Some(row))
                }
            }
        }
    };
    let _ = git.run_admin(&["worktree", "remove", "--force", &path]).await;
    if let Some(row) = row
        && let Err(why) = record(t.db(), &row)
    {
        return RevertOutcome::Skipped(format!("the revert evidence could not be written: {why}"));
    }
    outcome
}
