//! Per-unit worktrees (`git.isolation = "worktree"`): add from the integration branch, merge back, remove (22/06).

use std::path::{Path, PathBuf};

use crate::config::layers::Span;
use crate::config::vars::{Template, VarSource, VarValue};
use crate::git::runner::{Git, GitError, branch_name};

/// One unit's worktree on its unit branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitWorktree {
    pub path: PathBuf,
    pub branch: String,
}

/// How a unit branch merge into the integration branch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    /// The merge was aborted; the conflicting paths; the worktree is kept.
    Conflict(Vec<String>),
}

/// The variables of the `git.unit_branch` and `git.worktree_dir` templates; the unit names are empty for the folder alone.
pub struct UnitVars<'a> {
    pub plan: &'a str,
    pub wave: &'a str,
    pub unit: &'a str,
    pub library: &'a Path,
    pub root: &'a Path,
}

impl VarSource for UnitVars<'_> {
    fn get(&self, name: &str) -> Option<VarValue> {
        let text = |s: &str| Some(VarValue::Str(s.to_string()));
        match name {
            "plan.id" => text(self.plan),
            "wave.id" => text(self.wave),
            "unit.id" => text(self.unit),
            "library" => text(&self.library.to_string_lossy()),
            "project.root" => text(&self.root.to_string_lossy()),
            _ => None,
        }
    }
}

fn render(template: &str, vars: &UnitVars<'_>) -> Result<String, GitError> {
    let parsed = Template::parse(template, Span::default()).map_err(|e| GitError::Refused(e.to_string()))?;
    parsed.render_argv(vars).map_err(|e| GitError::Refused(e.to_string()))
}

/// The unit branch from `git.unit_branch`.
pub fn unit_branch(template: &str, vars: &UnitVars<'_>) -> Result<String, GitError> {
    let name = render(template, vars)?;
    if branch_name(&name) { Ok(name) } else { Err(GitError::Refused(format!("`{name}` is not a valid unit branch name"))) }
}

/// The folder all unit worktrees live in, from `git.worktree_dir`; a relative folder is under the project root.
pub fn base_dir(template: &str, vars: &UnitVars<'_>) -> Result<PathBuf, GitError> {
    let dir = PathBuf::from(render(template, vars)?);
    Ok(if dir.is_absolute() { dir } else { vars.root.join(dir) })
}

fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect()
}

/// The worktree folder of a unit: `<dir>/<plan>-<wave>-<unit>`.
pub fn unit_dir(dir: &Path, vars: &UnitVars<'_>) -> PathBuf {
    dir.join(format!("{}-{}-{}", clean(vars.plan), clean(vars.wave), clean(vars.unit)))
}

/// The message of the `--no-ff` merge of a unit branch; one bounded line.
pub fn merge_subject(branch: &str) -> String {
    let text: String = format!("chore: merge {branch}").chars().take(100).collect();
    if crate::git::runner::merge_message(&text) { text } else { "chore: merge unit".into() }
}

// [SOT:git:worktree] per-unit worktree: `worktree add <dir> -b <unit> <integ>`, merge `--no-ff` into the integration branch, remove when passed.
/// Adds the worktree at `path` (the unit's own folder) on the new branch `unit_branch`, started from `integ`.
pub async fn add(git: &Git, path: &Path, unit_branch: &str, integ: &str) -> Result<UnitWorktree, GitError> {
    if path.exists() {
        return Err(GitError::Failed(format!("worktree {} exists; `teff worktrees prune` removes the ones failed tasks left", path.display())));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git.run(&["worktree", "add", &path.to_string_lossy(), "-b", unit_branch, integ]).await?;
    Ok(UnitWorktree { path: path.to_path_buf(), branch: unit_branch.to_string() })
}

/// Merges the unit branch into `integ` (the main tree switches to it) with `--no-ff`.
/// A conflict is aborted and the main tree goes back to `integ`; the worktree stays.
pub async fn merge(git: &Git, wt: &UnitWorktree, integ: &str) -> Result<MergeOutcome, GitError> {
    if git.current_branch().await?.as_deref() != Some(integ) {
        git.run(&["switch", integ]).await?;
    }
    match git.run(&["merge", "--no-ff", "--no-edit", "-m", &merge_subject(&wt.branch), &wt.branch]).await {
        Ok(_) => Ok(MergeOutcome::Merged),
        Err(error) => {
            let paths = conflicts(git).await;
            let _ = git.run(&["merge", "--abort"]).await;
            if git.run(&["switch", integ]).await.is_err() {
                let _ = git.run(&["switch", "--discard-changes", integ]).await;
            }
            if paths.is_empty() { Err(error) } else { Ok(MergeOutcome::Conflict(paths)) }
        }
    }
}

/// The unmerged paths of the main tree.
async fn conflicts(git: &Git) -> Vec<String> {
    let Ok(status) = git.run(&["status", "--porcelain=v1", "-z"]).await else { return Vec::new() };
    status
        .split('\0')
        .filter(|row| row.len() > 3 && (row.as_bytes()[..2].contains(&b'U') || matches!(&row.as_bytes()[..2], b"AA" | b"DD")))
        .map(|row| row[3..].to_string())
        .collect()
}

/// Removes a clean worktree, then its merged branch.
pub async fn remove(git: &Git, wt: &UnitWorktree) -> Result<(), GitError> {
    git.run(&["worktree", "remove", &wt.path.to_string_lossy()]).await?;
    // The branch is merged: a failed delete leaves a harmless ref.
    let _ = git.run_admin(&["branch", "-d", &wt.branch]).await;
    Ok(())
}

/// Removes a worktree a failed task left, with its changes, then the unit branch, so the same wave and unit can start again.
pub async fn discard(git: &Git, wt: &UnitWorktree) -> Result<(), GitError> {
    git.run_admin(&["worktree", "remove", "--force", &wt.path.to_string_lossy()]).await?;
    // default taken: discard deletes the unit branch; a name outside the `u/` prefix is refused by the runner and stays
    if !wt.branch.is_empty() {
        let _ = git.run_admin(&["branch", "-D", &wt.branch]).await;
    }
    Ok(())
}

/// True when the unit holds no work: no commit on its branch beyond `base` and a clean tree.
pub async fn holds_no_work(git: &Git, wt: &UnitWorktree, base: &str) -> Result<bool, GitError> {
    let range = format!("{base}...{}", wt.branch);
    let counts = git.run_admin(&["rev-list", "--left-right", "--count", &range]).await?;
    let ahead: u64 = counts.split_whitespace().nth(1).and_then(|n| n.parse().ok()).ok_or_else(|| GitError::Failed(format!("unreadable commit count `{}`", counts.trim())))?;
    if ahead > 0 {
        return Ok(false);
    }
    let project = teff_store::ProjectRef { id: String::new(), name: String::new(), root: wt.path.clone(), is_git: true };
    let inside = Git::open(&wt.path, &project).ok_or_else(|| GitError::Failed("the unit worktree is not a git checkout".into()))?;
    Ok(inside.dirty().await?.is_empty())
}

/// Discards the worktree and branch when the unit holds no work; `Ok(false)` when it does (or cannot be told) and stays.
pub async fn discard_if_empty(git: &Git, wt: &UnitWorktree, base: &str) -> Result<bool, GitError> {
    if !holds_no_work(git, wt, base).await? {
        return Ok(false);
    }
    discard(git, wt).await?;
    Ok(true)
}

/// Lexical form for comparing paths: canonical when the path exists, `/` separators, no verbatim prefix, case folded on Windows.
fn norm(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = canon.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/').to_string();
    if cfg!(windows) { text.to_lowercase() } else { text }
}

fn under(path: &str, base: &str) -> bool {
    path.len() > base.len() && path.starts_with(base) && path.as_bytes()[base.len()] == b'/'
}

/// Worktrees under `dir` that a failed task left behind.
pub async fn list(git: &Git, dir: &Path) -> Result<Vec<UnitWorktree>, GitError> {
    let out = git.run(&["worktree", "list", "--porcelain"]).await?;
    let base = norm(dir);
    let mut found = Vec::new();
    let (mut path, mut branch) = (None::<String>, String::new());
    // A blank line ends each record; the final empty item flushes the last one.
    for line in out.lines().chain(std::iter::once("")) {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(p.to_string());
            branch.clear();
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            branch = b.to_string();
        } else if line.is_empty()
            && let Some(p) = path.take()
            && under(&norm(Path::new(&p)), &base)
        {
            found.push(UnitWorktree { path: PathBuf::from(p), branch: std::mem::take(&mut branch) });
        }
    }
    Ok(found)
}
