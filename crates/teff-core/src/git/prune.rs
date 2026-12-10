//! Local branch prune after planned turns; remote branches are never listed or touched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use super::GitPolicy;
use super::branch_kind::{BranchKind, classify};
use super::neverprune::{self, Mark};
use super::runner::{Git, GitError, branch_name};
use crate::config;
use crate::engine::Turn;
use crate::protocol::Event;

/// Why a local branch is not deleted, in the order the checks run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keep {
    Default,
    Protected,
    Current,
    Worktree(PathBuf),
    Marked(Mark),
    Policy,
    NotMerged,
    /// Same tip as the target it is merged into.
    Empty,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub delete: Vec<String>,
    pub keep: Vec<(String, Keep)>,
    /// Expired marks that `run` unset.
    pub swept: Vec<String>,
}

const LIST: &str = "--format=%(refname:short)%09%(objectname:short)%09%(committerdate:unix)%09%(subject)";

async fn local_branches(git: &Git) -> Result<Vec<String>, GitError> {
    let out = git.run_admin(&["for-each-ref", LIST, "refs/heads/"]).await?;
    Ok(out
        .lines()
        .filter_map(|line| line.split('\t').next())
        .filter(|name| branch_name(name))
        .map(String::from)
        .collect())
}

/// Branch name to the worktree path that has it checked out.
async fn worktree_branches(git: &Git) -> Result<BTreeMap<String, PathBuf>, GitError> {
    let out = git.run_admin(&["worktree", "list", "--porcelain"]).await?;
    let mut found = BTreeMap::new();
    let mut path = PathBuf::new();
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = PathBuf::from(p);
        } else if let Some(name) = line.strip_prefix("branch refs/heads/") {
            found.insert(name.to_string(), path.clone());
        }
    }
    Ok(found)
}

async fn exists(git: &Git, branch: &str) -> Result<bool, GitError> {
    if !branch_name(branch) {
        return Ok(false);
    }
    match git
        .run_admin(&["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .await
    {
        Ok(_) => Ok(true),
        Err(GitError::Failed(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

async fn same_tip(git: &Git, target: &str, branch: &str) -> Result<bool, GitError> {
    let out = git
        .run_admin(&["rev-list", "--left-right", "--count", &format!("{target}...{branch}")])
        .await?;
    let mut counts = out.split_whitespace();
    Ok(counts.next() == Some("0") && counts.next() == Some("0"))
}

struct View<'a> {
    git: &'a Git,
    cfg: &'a config::Git,
    branches: Vec<String>,
    head: Option<String>,
    trees: BTreeMap<String, PathBuf>,
    marks: BTreeMap<String, Mark>,
    merged: HashMap<String, HashSet<String>>,
}

impl View<'_> {
    async fn merged_into(&mut self, target: &str) -> Result<&HashSet<String>, GitError> {
        if !self.merged.contains_key(target) {
            let out = self
                .git
                .run_admin(&["branch", "--merged", target, "--format=%(refname:short)"])
                .await?;
            self.merged
                .insert(target.to_string(), out.lines().map(|l| l.trim().to_string()).collect());
        }
        Ok(&self.merged[target])
    }

    /// `None` means delete.
    async fn judge(&mut self, branch: &str) -> Result<Option<Keep>, GitError> {
        let cfg = self.cfg;
        if branch == cfg.base {
            return Ok(Some(Keep::Default));
        }
        if cfg.protect.iter().any(|p| p == branch) {
            return Ok(Some(Keep::Protected));
        }
        if self.head.as_deref() == Some(branch) {
            return Ok(Some(Keep::Current));
        }
        if let Some(path) = self.trees.get(branch) {
            return Ok(Some(Keep::Worktree(path.clone())));
        }
        if let Some(mark) = self.marks.get(branch) {
            return Ok(Some(Keep::Marked(*mark)));
        }
        let policy = match classify(cfg, branch) {
            BranchKind::Main => return Ok(Some(Keep::Default)),
            BranchKind::Unit => &cfg.prune.unit,
            BranchKind::Base => &cfg.prune.base,
            BranchKind::Integ => &cfg.prune.integ,
        };
        let mut targets = vec![cfg.base.clone()];
        match policy.as_str() {
            "after_main_merge" => {}
            "after_wave_merge" => targets.extend(
                self.branches
                    .iter()
                    .filter(|other| {
                        other.as_str() != branch
                            && matches!(classify(cfg, other), BranchKind::Base | BranchKind::Integ)
                    })
                    .cloned(),
            ),
            _ => return Ok(Some(Keep::Policy)),
        }
        let mut into = Vec::new();
        for target in targets {
            if self.merged_into(&target).await?.contains(branch) {
                into.push(target);
            }
        }
        if into.is_empty() {
            return Ok(Some(Keep::NotMerged));
        }
        for target in &into {
            if same_tip(self.git, target, branch).await? {
                return Ok(Some(Keep::Empty));
            }
        }
        Ok(None)
    }
}

// [SOT:git:prune] local branches to delete or keep, by policy kind, marks and merge state; reads only
pub async fn plan(git: &Git, cfg: &config::Git, now: i64) -> Result<Plan, GitError> {
    let mut plan = Plan::default();
    if !exists(git, &cfg.base).await? {
        return Ok(plan);
    }
    let mut view = View {
        git,
        cfg,
        branches: local_branches(git).await?,
        head: git.current_branch().await?,
        trees: worktree_branches(git).await?,
        marks: neverprune::marks(git, now).await?,
        merged: HashMap::new(),
    };
    for branch in view.branches.clone() {
        match view.judge(&branch).await? {
            Some(keep) => plan.keep.push((branch, keep)),
            None => plan.delete.push(branch),
        }
    }
    Ok(plan)
}

/// True when deleted, false when git refused `-d`; `-D` is not in the admin allow-list.
async fn delete(git: &Git, branch: &str) -> Result<bool, GitError> {
    match git.run_admin(&["branch", "-d", branch]).await {
        Ok(_) => Ok(true),
        Err(GitError::Failed(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

pub async fn run(git: &Git, cfg: &config::Git, now: i64, dry_run: bool) -> Result<Plan, GitError> {
    if dry_run {
        return plan(git, cfg, now).await;
    }
    let swept = neverprune::sweep(git, now).await?;
    let mut plan = plan(git, cfg, now).await?;
    plan.swept = swept;
    for branch in std::mem::take(&mut plan.delete) {
        if delete(git, &branch).await? {
            plan.delete.push(branch);
        } else {
            plan.keep.push((branch, Keep::NotMerged));
        }
    }
    Ok(plan)
}

impl GitPolicy {
    async fn prune_pass(&self, t: &Turn<'_>, cfg: &config::Git) -> Result<(), GitError> {
        let now = chrono::Utc::now().timestamp();
        neverprune::sweep(&self.git, now).await?;
        for branch in plan(&self.git, cfg, now).await?.delete {
            if t.cancelled() {
                break;
            }
            if self.before(t, "prune", &["branch", "-d", &branch], None).await.is_none() {
                continue;
            }
            if delete(&self.git, &branch).await? {
                Self::status(t, "prune", &branch).await;
            }
        }
        Ok(())
    }

    pub(super) async fn prune_after(&self, t: &Turn<'_>) {
        let cfg = &t.settings().workflow.git;
        if !cfg.enabled || t.cancelled() {
            return;
        }
        if let Err(e) = self.prune_pass(t, cfg).await {
            let message = e.to_string().lines().next().unwrap_or("git failed").to_string();
            t.io().emit(Event::Error { message }).await;
        }
    }
}
