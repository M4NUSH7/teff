//! The `/branches` view of local branches and the `teffOwner` record written by `plan_start`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::neverprune::{self, Mark};
use super::runner::{Git, GitError};
use crate::commands::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{Event, TextKind};

const MAX_ROWS: usize = 60;
const COMMIT_WIDTH: usize = 28;
const REFS: &str = "--format=%(refname:short)%09%(objectname:short)%09%(committerdate:unix)%09%(subject)";
const OWNERS: &str = r"^branch\..*\.teffowner$";
const COLUMNS: [usize; 6] = [16, 16, 10, 7, 8, 30];

// [SOT:git:branches] one row per local branch: worktree, owner, ahead/behind base, merged, last commit, mark
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub branch: String,
    pub current: bool,
    pub worktree: Option<PathBuf>,
    pub owner: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub merged: bool,
    pub last_commit: (i64, String),
    pub mark: Option<Mark>,
}

/// The default branch first, then the newest commit first; ahead/behind is filled for the shown rows only.
pub async fn list(git: &Git, base: &str, now: i64) -> Result<Vec<Row>, GitError> {
    let refs = git.run_admin(&["for-each-ref", REFS, "refs/heads/"]).await?;
    let worktrees = worktrees(git).await?;
    let owners = owners(git).await?;
    let marks = neverprune::marks(git, now).await?;
    let merged = merged(git, base).await;
    let current = git.current_branch().await.ok().flatten();
    let mut rows: Vec<Row> = refs
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            let branch = fields.next()?.to_string();
            let _short_sha = fields.next()?;
            let time = fields.next()?.trim().parse().ok()?;
            let subject = fields.next().unwrap_or_default().to_string();
            Some(Row {
                current: current.as_deref() == Some(branch.as_str()),
                worktree: worktrees.get(&branch).cloned(),
                owner: owners.get(&branch).cloned(),
                ahead: 0,
                behind: 0,
                merged: merged.contains(&branch),
                last_commit: (time, subject),
                mark: marks.get(&branch).copied(),
                branch,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        (b.branch == base)
            .cmp(&(a.branch == base))
            .then(b.last_commit.0.cmp(&a.last_commit.0))
            .then(a.branch.cmp(&b.branch))
    });
    for row in rows.iter_mut().take(MAX_ROWS).filter(|r| r.branch != base) {
        let range = format!("{base}...{}", row.branch);
        let counts = git.run_admin(&["rev-list", "--left-right", "--count", &range]).await;
        let mut numbers = counts.iter().flat_map(|c| c.split_whitespace()).filter_map(|n| n.parse::<u32>().ok());
        row.behind = numbers.next().unwrap_or(0);
        row.ahead = numbers.next().unwrap_or(0);
    }
    Ok(rows)
}

/// Branch to the worktree that has it checked out.
async fn worktrees(git: &Git) -> Result<HashMap<String, PathBuf>, GitError> {
    let out = git.run_admin(&["worktree", "list", "--porcelain"]).await?;
    let mut found = HashMap::new();
    let mut path: Option<PathBuf> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p.trim()));
        } else if let (Some(branch), Some(p)) = (line.strip_prefix("branch refs/heads/"), &path) {
            found.entry(branch.trim().to_string()).or_insert_with(|| p.clone());
        }
    }
    Ok(found)
}

async fn owners(git: &Git) -> Result<BTreeMap<String, String>, GitError> {
    let out = match git.run_admin(&["config", "--local", "--get-regexp", OWNERS]).await {
        Ok(out) => out,
        Err(GitError::Failed(line)) if line == "git failed" => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    let mut found = BTreeMap::new();
    for line in out.lines() {
        let Some((variable, value)) = line.split_once(' ') else {
            continue;
        };
        let name = variable.strip_prefix("branch.").and_then(|v| v.strip_suffix(".teffowner"));
        if let Some(name) = name {
            found.insert(name.to_string(), value.trim().to_string());
        }
    }
    Ok(found)
}

/// Empty when `base` does not exist.
async fn merged(git: &Git, base: &str) -> HashSet<String> {
    git.run_admin(&["branch", "--merged", base, "--format=%(refname:short)"])
        .await
        .map(|out| out.lines().map(|l| l.trim().to_string()).collect())
        .unwrap_or_default()
}

/// Worktree paths relative to the project root when inside or next to it.
pub fn relocate(rows: &mut [Row], root: &Path) {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    for row in rows {
        let Some(path) = &row.worktree else { continue };
        let real = path.canonicalize().unwrap_or_else(|_| path.clone());
        let inside = real.strip_prefix(&root).ok().map(Path::to_path_buf);
        let next_to = || {
            let rest = real.strip_prefix(root.parent()?).ok()?;
            Some(Path::new("..").join(rest))
        };
        if let Some(relative) = inside.or_else(next_to) {
            row.worktree = Some(relative);
        }
    }
}

fn slash(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.is_empty() { ".".into() } else { text }
}

fn day(time: i64) -> String {
    chrono::DateTime::from_timestamp(time, 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "-".into())
}

fn clip(text: String, width: usize) -> String {
    if text.chars().count() <= width {
        return text;
    }
    let head: String = text.chars().take(width - 3).collect();
    format!("{head}...")
}

fn pad(cell: &str, width: usize) -> String {
    let len = cell.chars().count();
    if len >= width {
        format!("{cell} ")
    } else {
        format!("{cell}{}", " ".repeat(width - len))
    }
}

fn line(cells: [String; 7]) -> String {
    let mut out = String::new();
    for (cell, width) in cells.iter().zip(COLUMNS) {
        out.push_str(&pad(cell, width));
    }
    out.push_str(&cells[6]);
    out
}

fn mark_cell(mark: Option<Mark>, now: i64) -> String {
    match mark.filter(|m| m.active(now)) {
        None => "-".into(),
        Some(Mark::Forever) => "until cleared".into(),
        Some(Mark::Until(secs)) => chrono::DateTime::from_timestamp(secs, 0)
            .map(|t| format!("until {} UTC", t.format("%Y-%m-%d %H:%M")))
            .unwrap_or_else(|| "until cleared".into()),
    }
}

pub fn render(rows: &[Row], base: &str, now: i64) -> String {
    let dash = || "-".to_string();
    let mut lines = vec![line([
        "branch".into(),
        "worktree".into(),
        "owner".into(),
        "+/-".into(),
        "merged".into(),
        "last commit".into(),
        "neverprune".into(),
    ])];
    for row in rows.iter().take(MAX_ROWS) {
        let is_base = row.branch == base;
        let name = if row.current { format!("{} *", row.branch) } else { row.branch.clone() };
        let merged = match (is_base, row.merged) {
            (true, _) => dash(),
            (false, true) => "yes".into(),
            (false, false) => "no".into(),
        };
        let commit = clip(format!("{} {}", day(row.last_commit.0), row.last_commit.1), COMMIT_WIDTH);
        lines.push(line([
            name,
            row.worktree.as_deref().map(slash).unwrap_or_else(dash),
            row.owner.clone().unwrap_or_else(dash),
            format!("{}/{}", row.ahead, row.behind),
            merged,
            commit,
            mark_cell(row.mark, now),
        ]));
    }
    if rows.len() > MAX_ROWS {
        lines.push(format!("({} more not shown)", rows.len() - MAX_ROWS));
    }
    lines.join("\n")
}

/// Advisory: the first 8 characters of the session id, stored as `branch.<name>.teffOwner`.
pub async fn record_owner(git: &Git, branch: &str, session: &str) -> Result<(), GitError> {
    let owner: String = session.chars().take(8).collect();
    git.run_admin(&["config", "--local", &format!("branch.{branch}.teffOwner"), &owner])
        .await
        .map(|_| ())
}

pub struct BranchesCommand {
    spec: CommandSpec,
    git: Option<Arc<Git>>,
}

impl BranchesCommand {
    pub fn new(git: Option<Arc<Git>>) -> Self {
        Self {
            spec: CommandSpec::new("branches", "List local branches with owner, ahead/behind and neverprune", "/branches"),
            git,
        }
    }

    async fn text(&self, base: &str, root: &Path) -> Result<String, GitError> {
        let Some(git) = &self.git else {
            return Ok("not a git repository".into());
        };
        let now = chrono::Utc::now().timestamp();
        let mut rows = list(git, base, now).await?;
        relocate(&mut rows, root);
        Ok(render(&rows, base, now))
    }
}

impl Command for BranchesCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let base = cx.settings().workflow.git.base.clone();
            let event = match self.text(&base, cx.root()).await {
                Ok(text) => Event::Text {
                    kind: TextKind::Finding,
                    text,
                    done: true,
                },
                Err(e) => Event::Error {
                    message: e.to_string(),
                },
            };
            let _ = cx.events().send(event).await;
        })
    }
}
