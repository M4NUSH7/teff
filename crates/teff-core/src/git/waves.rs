//! Wave git flow: integration branch from the base, ship by merge, squash or pull request, wave tag (22/03).

use futures_util::future::BoxFuture;

use crate::config::Git as GitCfg;
use crate::config::layers::Span;
use crate::config::vars::{Template, VarSource, VarValue};
use crate::git::runner::{Git, GitError, branch_name};
use crate::git::{kind, subject};
use crate::repo::{PrRef, PrRequest, RepoClient};
use crate::workflow::waves::Wave;

/// The refs of one wave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaveRefs {
    pub integ: String,
    pub base: String,
    /// Empty when `git.wave_tag` is empty.
    pub tag: String,
}

/// `git.ship`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShipMode {
    MergeNoFf,
    Squash,
    Pr,
    Off,
}

impl ShipMode {
    /// The `git.ship` value; `None` for any other text.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "merge-no-ff" => Some(Self::MergeNoFf),
            "squash" => Some(Self::Squash),
            "pr" => Some(Self::Pr),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShipOutcome {
    /// Merged into the base; the merge commit and the tag (empty when none).
    Merged { sha: String, tag: String },
    PullRequest(PrRef),
    /// `off`, or a required step failed: the integration branch stays.
    Left { reason: String },
}

/// The answer to the dirty-tree question of `git.dirty_tree = "ask"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirtyAnswer {
    Continue,
    Stash,
}

/// What the wave git flow asks of the session: the `pre_git` hooks, the dirty-tree question and the pushes.
pub trait WaveGuard: Send + Sync {
    /// Runs the `pre_git` hooks for an action; `Err` carries the hook's reason.
    fn before<'a>(&'a self, _action: &'a str, _args: &'a [&'a str]) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    /// Asks the user about `files` uncommitted files; `None`: nobody to ask, or the user said no.
    fn ask_dirty<'a>(&'a self, _files: usize) -> BoxFuture<'a, Option<DirtyAnswer>> {
        Box::pin(async { None })
    }

    /// Pushes the branches and the tag by the push kinds; the reasons of the refs that were not pushed.
    fn push<'a>(&'a self, _branches: &'a [String], _tag: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// A guard that allows everything and pushes nothing.
pub struct NoGuard;

impl WaveGuard for NoGuard {}

// [SOT:git:waves] S2: the wave's git context; variables in the branch and tag templates are rendered from `plan_id` and the wave.
pub struct WaveGit<'a> {
    pub git: &'a Git,
    pub cfg: &'a GitCfg,
    pub plan_id: &'a str,
    pub repo: Option<&'a dyn RepoClient>,
}

struct WaveVars<'a> {
    plan: &'a str,
    wave: &'a str,
}

impl VarSource for WaveVars<'_> {
    fn get(&self, name: &str) -> Option<VarValue> {
        match name {
            "plan.id" => Some(VarValue::Str(self.plan.into())),
            "wave.id" => Some(VarValue::Str(self.wave.into())),
            _ => None,
        }
    }
}

/// Marks the wave id while the integration template is read back.
const PROBE: &str = "\u{1}";

impl WaveGit<'_> {
    fn render(&self, text: &str, wave: &str) -> Result<String, GitError> {
        let template = Template::parse(text, Span::default()).map_err(|e| GitError::Refused(e.to_string()))?;
        template
            .render_argv(&WaveVars { plan: self.plan_id, wave })
            .map_err(|e| GitError::Refused(e.to_string()))
    }

    /// The wave id inside `integ`, read back from the integration template.
    fn wave_of(&self, integ: &str) -> Option<String> {
        let probe = self.render(&self.cfg.integ_branch, PROBE).ok()?;
        let (head, tail) = probe.split_once(PROBE)?;
        let id = integ.strip_prefix(head)?.strip_suffix(tail.rsplit(PROBE).next()?)?;
        (!id.is_empty() && self.render(&self.cfg.integ_branch, id).ok()? == integ).then(|| id.to_string())
    }

    // [SOT:git:wave-subject] `chore(wave): merge <wave id> <plan slug>`; the integration branch name when that fails the subject rules
    fn subject(&self, refs: &WaveRefs) -> String {
        let wave = self.wave_of(&refs.integ);
        let slug = kind::slug(self.plan_id);
        let text = match &wave {
            Some(wave) => format!("chore(wave): merge {wave} {slug}"),
            None => format!("chore(wave): merge {}", refs.integ),
        };
        if subject::valid(&text, &[]) { text } else { format!("chore(wave): merge {}", refs.integ) }
    }

    /// Creates the integration branch from the base and returns the refs of the wave.
    pub async fn start_wave(&self, wave: &Wave) -> Result<WaveRefs, GitError> {
        self.start_wave_with(wave, &NoGuard).await
    }

    /// The previous wave's integration branch when that wave was not merged (`git.ship` `pr` or `off`) and the checkout is still on it.
    async fn stacked_on(&self) -> Option<String> {
        if !matches!(ShipMode::parse(&self.cfg.ship), Some(ShipMode::Pr | ShipMode::Off)) {
            return None;
        }
        let current = self.git.current_branch().await.ok()??;
        (current != self.cfg.base && self.wave_of(&current).is_some()).then_some(current)
    }

    /// Like `start_wave`, with the session's hooks and questions: the dirty-tree question, then `pre_git` for the stash and the branch.
    pub async fn start_wave_with(&self, wave: &Wave, guard: &dyn WaveGuard) -> Result<WaveRefs, GitError> {
        let integ = self.render(&self.cfg.integ_branch, &wave.id)?;
        let tag = if self.cfg.wave_tag.is_empty() { String::new() } else { self.render(&self.cfg.wave_tag, &wave.id)? };
        if !branch_name(&integ) || (!tag.is_empty() && !branch_name(&tag)) {
            return Err(GitError::Refused(format!("`{integ}` or `{tag}` is not a valid ref name")));
        }
        let base = self.cfg.base.clone();
        let from = self.stacked_on().await.unwrap_or_else(|| base.clone());
        let dirty = self.git.dirty().await?;
        let mut stash = false;
        if !dirty.is_empty() {
            let refused = || {
                GitError::Refused(format!("working tree has {} uncommitted files (workflow.git.dirty_tree = {}); next: commit or stash the changes, or set workflow.git.dirty_tree to stash", dirty.len(), self.cfg.dirty_tree))
            };
            stash = match self.cfg.dirty_tree.as_str() {
                "stash" => true,
                "continue" => false,
                "ask" => match guard.ask_dirty(dirty.len()).await {
                    Some(DirtyAnswer::Stash) => true,
                    Some(DirtyAnswer::Continue) => false,
                    None => return Err(refused()),
                },
                _ => return Err(refused()),
            };
        }
        let message = format!("teff wave {}", wave.id);
        let stash_args = ["stash", "push", "-u", "-m", &message];
        let switch_args = ["switch", "-c", &integ, &from];
        if stash {
            guard.before("stash", &stash_args).await.map_err(GitError::Refused)?;
        }
        guard.before("branch", &switch_args).await.map_err(GitError::Refused)?;
        if stash {
            self.git.run(&stash_args).await?;
        }
        self.git.run(&switch_args).await?;
        Ok(WaveRefs { integ, base, tag })
    }

    /// The first `git.ship_requires` step missing from `passed` (steps that passed or only warned).
    pub fn required_failed(&self, passed: &[&str]) -> Option<String> {
        self.cfg.ship_requires.iter().find(|step| !passed.contains(&step.as_str())).map(|step| format!("required step `{step}` did not pass"))
    }

    /// Ships the wave; a protected base (`git.protect_default`) is left for `ship_approved`.
    pub async fn ship(&self, refs: &WaveRefs, mode: ShipMode) -> Result<ShipOutcome, GitError> {
        self.ship_with(refs, mode, &NoGuard).await
    }

    /// Like `ship`, with the session's hooks and pushes.
    pub async fn ship_with(&self, refs: &WaveRefs, mode: ShipMode, guard: &dyn WaveGuard) -> Result<ShipOutcome, GitError> {
        if matches!(mode, ShipMode::MergeNoFf | ShipMode::Squash) && self.cfg.protect_default {
            return Ok(ShipOutcome::Left {
                reason: format!("base {} is protected (workflow.git.protect_default): approve or /override, then ship again", refs.base),
            });
        }
        self.ship_approved_with(refs, mode, guard).await
    }

    /// Ships the wave after the protected-base question was answered yes.
    pub async fn ship_approved(&self, refs: &WaveRefs, mode: ShipMode) -> Result<ShipOutcome, GitError> {
        self.ship_approved_with(refs, mode, &NoGuard).await
    }

    /// Like `ship_approved`, with the session's hooks and pushes: the branch before a pull request; the base and the tag after a merge.
    pub async fn ship_approved_with(&self, refs: &WaveRefs, mode: ShipMode, guard: &dyn WaveGuard) -> Result<ShipOutcome, GitError> {
        let subject = self.subject(refs);
        match mode {
            ShipMode::Off => Ok(ShipOutcome::Left { reason: format!("workflow.git.ship = off: {} stays", refs.integ) }),
            ShipMode::Pr => {
                let Some(repo) = self.repo else {
                    return Ok(ShipOutcome::Left { reason: "workflow.git.ship = pr needs a repo client".into() });
                };
                let skipped = guard.push(std::slice::from_ref(&refs.integ), "").await.map_err(GitError::Failed)?;
                if !skipped.is_empty() {
                    return Err(GitError::Failed(format!("no pull request: {} was not pushed ({})", refs.integ, skipped.join("; "))));
                }
                let request = PrRequest { head: refs.integ.clone(), base: refs.base.clone(), title: subject, ..Default::default() };
                let pr = repo.open_pr(&request).await.map_err(|e| GitError::Failed(e.to_string()))?;
                Ok(ShipOutcome::PullRequest(pr))
            }
            ShipMode::MergeNoFf | ShipMode::Squash => {
                let sign = self.cfg.sign_commits;
                let merge_args: Vec<&str> = match (mode, sign) {
                    (ShipMode::Squash, _) => vec!["merge", "--squash", &refs.integ],
                    (_, true) => vec!["merge", "-S", "--no-ff", "--no-edit", "-m", &subject, &refs.integ],
                    (_, false) => vec!["merge", "--no-ff", "--no-edit", "-m", &subject, &refs.integ],
                };
                // Every hook is asked before anything is written, so a denial leaves the checkout where it was.
                guard.before("branch", &["switch", &refs.base]).await.map_err(GitError::Refused)?;
                guard.before("merge", &merge_args).await.map_err(GitError::Refused)?;
                if !refs.tag.is_empty() {
                    guard.before("tag", &["tag", &refs.tag]).await.map_err(GitError::Refused)?;
                }
                self.git.run(&["switch", &refs.base]).await?;
                if let Err(e) = self.merge(&merge_args, mode == ShipMode::Squash, &subject).await {
                    return Err(self.recover(refs, e).await);
                }
                let sha = self.git.run(&["rev-parse", "--verify", "HEAD"]).await?.trim().to_string();
                if !refs.tag.is_empty() {
                    self.git.run(&["tag", &refs.tag]).await?;
                }
                guard.push(std::slice::from_ref(&refs.base), &refs.tag).await.map_err(GitError::Failed)?;
                Ok(ShipOutcome::Merged { sha, tag: refs.tag.clone() })
            }
        }
    }

    /// The merge, and for a squash the commit that records it.
    async fn merge(&self, args: &[&str], squash: bool, subject: &str) -> Result<(), GitError> {
        self.git.run(args).await?;
        if squash {
            self.git.commit_staged(subject, self.cfg.sign_commits).await?;
        }
        Ok(())
    }

    /// Puts the checkout back on the integration branch after a failed merge; the error names the conflicting paths.
    async fn recover(&self, refs: &WaveRefs, error: GitError) -> GitError {
        let paths = self.conflicts().await;
        // A squash leaves no MERGE_HEAD, so `merge --abort` can fail there; the switch then discards the half-merge.
        let _ = self.git.run(&["merge", "--abort"]).await;
        if self.git.run(&["switch", &refs.integ]).await.is_err() {
            let _ = self.git.run(&["switch", "--discard-changes", &refs.integ]).await;
        }
        match error {
            GitError::Failed(message) if !paths.is_empty() => GitError::Failed(format!("{message}; conflicts in {}", paths.join(", "))),
            other => other,
        }
    }

    /// The unmerged paths of the working tree.
    async fn conflicts(&self) -> Vec<String> {
        let Ok(status) = self.git.run(&["status", "--porcelain=v1", "-z"]).await else { return Vec::new() };
        status
            .split('\0')
            .filter(|row| row.len() > 3 && (row.as_bytes()[..2].contains(&b'U') || matches!(&row.as_bytes()[..2], b"AA" | b"DD")))
            .map(|row| row[3..].to_string())
            .collect()
    }
}
