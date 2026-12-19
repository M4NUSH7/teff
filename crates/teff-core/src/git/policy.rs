use std::collections::HashMap;
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use teff_gate::plan::Plan;

use super::{Git, kind, runner, subject};
use crate::engine::Turn;
use crate::gate::GateBridge;
use crate::hooks::{HookDecision, HookEvent, HookOutcome};
use crate::protocol::{ApprovalDecision, Event, Role};
use crate::utility::Recorder;
use crate::workflow::{GitFlow, RoutedTask, TaskReport};

#[derive(Default)]
struct PlanState {
    kind: String,
    committed: bool,
}

/// How one `commit_in` ended.
enum Committed {
    Yes,
    /// Nothing to commit, or the turn was cancelled.
    No,
    /// The `pre_git` hook or the subject check said no; the reason.
    Denied(String),
}

pub struct GitPolicy {
    pub(super) git: Git,
    plans: Mutex<HashMap<(String, u32), PlanState>>,
}

impl GitPolicy {
    pub fn new(git: Git) -> Self {
        Self {
            git,
            plans: Mutex::new(HashMap::new()),
        }
    }

    fn key(t: &Turn<'_>) -> (String, u32) {
        (t.session().0.clone(), t.number())
    }

    pub(super) async fn before(
        &self,
        t: &Turn<'_>,
        action: &str,
        args: &[&str],
        message: Option<&str>,
    ) -> Option<HookOutcome> {
        self.check(t, action, args, message).await.ok()
    }

    /// [`before`](Self::before) with the reason of a denial.
    async fn check(
        &self,
        t: &Turn<'_>,
        action: &str,
        args: &[&str],
        message: Option<&str>,
    ) -> Result<HookOutcome, String> {
        if t.cancelled() {
            return Err("cancelled".into());
        }
        let reply = t
            .hooks()
            .fire(&HookEvent::PreGit {
                session: t.session().clone(),
                action: action.into(),
                args: args.iter().map(|s| s.to_string()).collect(),
                message: message.map(String::from),
            })
            .await;
        let denied = reply.decision == Some(HookDecision::Deny)
            || (reply.decision == Some(HookDecision::Ask)
                && t.approve(
                    format!("git {action}"),
                    reply.reason.clone().unwrap_or_default(),
                )
                .await
                    == ApprovalDecision::Deny);
        if denied {
            let reason = reply
                .reason
                .unwrap_or_else(|| "pre_git hook denied action".into());
            t.io()
                .emit(Event::Denied {
                    action: format!("git {action}"),
                    reason: reason.clone(),
                })
                .await;
            Err(reason)
        } else {
            Ok(reply)
        }
    }

    pub(super) async fn status(t: &Turn<'_>, verb: &str, target: &str) {
        t.io()
            .emit(Event::Status {
                role: Role::Orchestrator,
                task: None,
                verb: verb.into(),
                target: target.into(),
                reason: None,
            })
            .await;
    }

    async fn error(t: &Turn<'_>, error: impl std::fmt::Display) {
        t.io()
            .emit(Event::Error {
                message: error
                    .to_string()
                    .lines()
                    .next()
                    .unwrap_or("git failed")
                    .into(),
            })
            .await;
    }

    async fn start(&self, t: &Turn<'_>, plan: &Plan) -> Result<(), String> {
        self.plans
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&Self::key(t));
        let config = &t.settings().workflow.git;
        if !config.enabled {
            return Ok(());
        }
        let dirty = self.git.dirty().await.map_err(|e| e.to_string())?;
        if !dirty.is_empty() {
            match config.dirty_tree.as_str() {
                "ask" => {
                    let action = format!("working tree has {} uncommitted files", dirty.len());
                    if t.approve(action.clone(), "continue?".into()).await == ApprovalDecision::Deny
                    {
                        return Err(action);
                    }
                }
                "stash" => {
                    let message = format!("teff {}", t.session().0);
                    let args = ["stash", "push", "-u", "-m", &message];
                    if self.before(t, "stash", &args, None).await.is_none() {
                        return Err("git stash denied".into());
                    }
                    self.git.run(&args).await.map_err(|e| e.to_string())?;
                    Self::status(t, "stash", &message).await;
                }
                _ => {}
            }
        }
        let gate = t.get::<GateBridge>();
        let kind = kind::decide(gate.as_ref().map(|g| g.asker().as_ref()), plan);
        let current = self.git.current_branch().await.map_err(|e| e.to_string())?;
        let mut create = false;
        let target = if config.on_base.contains(&kind) && !config.protect_default {
            (current.as_deref() != Some(&config.base)).then(|| config.base.clone())
        } else if current.as_deref() == Some(&config.base) {
            let pattern = config
                .branch
                .get(&kind)
                .or_else(|| config.branch.get("feature"))
                .ok_or_else(|| "git branch.feature is missing".to_string())?;
            let stem = pattern.replace("{slug}", &kind::slug(&plan.understanding));
            let mut name = stem.clone();
            let mut suffix = 2;
            while !self
                .git
                .run(&["branch", "--list", &name])
                .await
                .map_err(|e| e.to_string())?
                .trim()
                .is_empty()
            {
                name = format!("{stem}-{suffix}");
                suffix += 1;
            }
            create = true;
            Some(name)
        } else {
            None
        };
        if let Some(mut target) = target {
            let args = if create {
                vec!["switch", "-c", &target]
            } else {
                vec!["switch", &target]
            };
            let Some(reply) = self.before(t, "branch", &args, None).await else {
                return Err("git branch denied".into());
            };
            if let Some(renamed) = reply
                .input
                .as_ref()
                .and_then(|i| i.get("branch"))
                .and_then(|v| v.as_str())
            {
                target = renamed.into();
            }
            let args = if create {
                vec!["switch", "-c", &target]
            } else {
                vec!["switch", &target]
            };
            self.git.run(&args).await.map_err(|e| e.to_string())?;
            if create {
                let _ = super::branches::record_owner(&self.git, &target, &t.session().0).await;
            }
            Self::status(t, "branch", &target).await;
        }
        self.plans.lock().unwrap_or_else(|p| p.into_inner()).insert(
            Self::key(t),
            PlanState {
                kind,
                committed: false,
            },
        );
        Ok(())
    }

    fn ids(t: &Turn<'_>) -> Vec<String> {
        let mut ids = Vec::new();
        for role in [
            Role::Orchestrator,
            Role::Implementor,
            Role::Worker,
            Role::Reviewer,
            Role::Utility,
        ] {
            if let Some(key) = t.shared().models.current(role) {
                ids.extend([key.provider, key.model]);
            }
        }
        let roles = &t.settings().workflow.roles;
        for list in [
            &roles.default,
            &roles.orchestrator,
            &roles.implementor,
            &roles.worker,
            &roles.reviewer,
            &roles.utility,
        ] {
            for key in list {
                ids.extend([key.provider.clone(), key.model.clone()]);
            }
        }
        if let Ok(picked) = t.shared().models.pick(Role::Utility) {
            ids.extend([picked.key.provider, picked.key.model]);
        }
        ids
    }

    async fn commit(
        &self,
        t: &Turn<'_>,
        plan: &Plan,
        paths: &[String],
        title: &str,
        kind: &str,
    ) -> Result<bool, super::GitError> {
        Ok(matches!(self.commit_in(&self.git, t, plan, paths, title, kind).await?, Committed::Yes))
    }

    /// `commit` in the checkout of `git`: the project tree, or a unit's worktree.
    async fn commit_in(
        &self,
        git: &Git,
        t: &Turn<'_>,
        plan: &Plan,
        paths: &[String],
        title: &str,
        kind: &str,
    ) -> Result<Committed, super::GitError> {
        let changed = git.changed(paths).await?;
        if changed.is_empty() || t.cancelled() {
            return Ok(Committed::No);
        }
        let ids = Self::ids(t);
        let rec = Some(Recorder {
            db: t.db(),
            session: t.session(),
            turn: t.number(),
        });
        let mut message = subject::generate(
            t.shared().models.as_ref(),
            kind,
            &plan.understanding,
            title,
            &changed,
            &ids,
            rec,
        )
        .await;
        let reply = match self
            .check(
                t,
                "commit",
                &["commit", "-F", "<message-file>"],
                Some(&message),
            )
            .await
        {
            Ok(reply) => reply,
            Err(reason) => return Ok(Committed::Denied(reason)),
        };
        if let Some(renamed) = reply
            .input
            .as_ref()
            .and_then(|i| i.get("message"))
            .and_then(|v| v.as_str())
        {
            message = renamed.into();
        }
        if !subject::valid(&message, &ids) {
            let reason = "invalid commit subject; next: write the subject as {unit}: {what changed for a user}";
            t.io()
                .emit(Event::Denied {
                    action: "git commit".into(),
                    reason: reason.into(),
                })
                .await;
            return Ok(Committed::Denied(reason.into()));
        }
        let branch = git
            .current_branch()
            .await?
            .unwrap_or_else(|| "HEAD".into());
        let parent = git
            .run(&["rev-parse", "--verify", "HEAD"])
            .await
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let sign = t.settings().workflow.git.sign_commits;
        let sha = git.commit_with(&changed, &message, sign).await?;
        Self::record(t, &sha, parent, &branch, &changed, &message);
        t.io()
            .emit(Event::Commit {
                subject: message,
                branch,
                sha,
            })
            .await;
        Ok(Committed::Yes)
    }

    /// [`GitFlow::task_done`] for a unit in its worktree (22/06): the same `pre_git` hook, subject check, `commits` row, `commit` setting and signing.
    /// `Err` is why the unit must not be merged: a denied commit, a deferred check, a setting that leaves the work uncommitted, or a git failure.
    pub async fn unit_done(&self, t: &Turn<'_>, plan: &Plan, task: &RoutedTask, r: &TaskReport, unit: &Git) -> Result<(), String> {
        let config = &t.settings().workflow.git;
        if !successful(r) {
            return Ok(());
        }
        if !r.deferred.is_empty() {
            return Err(format!("task {} still has deferred checks ({}); it is neither committed nor merged until they pass", task.task.id, r.deferred.join(", ")));
        }
        if config.commit != "per_task" {
            let pending = unit.changed(&task.task.write_set).await.map_err(|e| e.to_string())?;
            if pending.is_empty() {
                return Ok(());
            }
            return Err(format!("git.commit is `{}`, so teff does not commit task {}: its {} changed file(s) stay uncommitted and are not merged", config.commit, task.task.id, pending.len()));
        }
        let kind = {
            let known = self.plans.lock().unwrap_or_else(|p| p.into_inner()).get(&Self::key(t)).map(|s| s.kind.clone());
            match known {
                Some(kind) => kind,
                None => {
                    // A worktree run never calls `plan_start`: decide the plan's kind once, here.
                    let gate = t.get::<GateBridge>();
                    let kind = kind::decide(gate.as_ref().map(|g| g.asker().as_ref()), plan);
                    self.plans.lock().unwrap_or_else(|p| p.into_inner()).insert(Self::key(t), PlanState { kind: kind.clone(), committed: false });
                    kind
                }
            }
        };
        match self.commit_in(unit, t, plan, &task.task.write_set, &task.task.title, &kind).await {
            Ok(Committed::Denied(reason)) => Err(reason),
            Ok(Committed::Yes | Committed::No) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    // [SOT:git:checkpoint] Commits `paths` through the same subject, `pre_git`, signing and `commits` row path as a task commit; the new HEAD sha.
    pub async fn checkpoint(&self, t: &Turn<'_>, plan: &Plan, paths: &[String], title: &str, _kind: &str) -> Result<Option<String>, String> {
        let config = &t.settings().workflow.git;
        if !config.enabled || config.commit != "per_task" {
            return Ok(None);
        }
        let kind = {
            let known = self
                .plans
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&Self::key(t))
                .map(|s| s.kind.clone());
            match known {
                Some(kind) => kind,
                None => {
                    let gate = t.get::<GateBridge>();
                    kind::decide(gate.as_ref().map(|g| g.asker().as_ref()), plan)
                }
            }
        };
        match self.commit_in(&self.git, t, plan, paths, title, &kind).await {
            Ok(Committed::Yes) => {
                let sha = self
                    .git
                    .run(&["rev-parse", "--verify", "HEAD"])
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(Some(sha.trim().to_string()))
            }
            Ok(Committed::No) => Ok(None),
            Ok(Committed::Denied(reason)) => Err(reason),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Records the `--no-ff` merge commit of a unit branch (22/06) in `commits`, as `commit_in` records its own commits; `git` is the checkout the merge was made in.
    pub async fn record_merge(&self, t: &Turn<'_>, git: &Git, parent: Option<String>, unit_branch: &str, paths: &[String]) -> Result<(), super::GitError> {
        let sha = git.run(&["rev-parse", "--verify", "HEAD"]).await?.trim().to_string();
        let branch = git.current_branch().await?.unwrap_or_else(|| "HEAD".into());
        Self::record(t, &sha, parent, &branch, paths, &super::worktree::merge_subject(unit_branch));
        Ok(())
    }

    // [SOT:lineage:commits] writer of the commits row; run_id has no concept yet and stays NULL
    fn record(t: &Turn<'_>, sha: &str, parent: Option<String>, branch: &str, paths: &[String], subject: &str) {
        let row = (
            sha.to_string(),
            parent,
            branch.to_string(),
            t.session().0.clone(),
            i64::from(t.number()),
            t.get::<crate::memory::DecisionLog>().and_then(|l| l.current(t.session())),
            paths.join("
"),
            subject.to_string(),
        );
        t.db().submit(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO commits (sha, parent_sha, branch, session_id, turn, run_id, decision_id, paths, subject, made_by_teff, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, 1, ?9)",
                rusqlite::params![row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7, teff_store::now_ms()],
            )?;
            Ok(())
        });
        let root = &t.shared().root;
        let format = crate::links::blob::object_format(root);
        let files: Vec<(String, String)> = paths
            .iter()
            .filter_map(|path| {
                let bytes = std::fs::read(root.join(path)).ok()?;
                Some((path.clone(), crate::links::blob::blob_of(&bytes, format)))
            })
            .collect();
        let _ = crate::provenance::match_commit(t.db(), sha, &files);
    }

    async fn push(&self, t: &Turn<'_>) -> Result<(), super::GitError> {
        let config = &t.settings().workflow.git;
        if config.push == "never" || t.cancelled() {
            return Ok(());
        }
        let Some(branch) = self.git.current_branch().await? else {
            return Ok(());
        };
        self.push_ref(t, branch, false).await.map(|_| ())
    }

    /// Pushes the refs a shipped wave leaves, each through the push kinds, `pre_git` and `git.push` (22/03).
    pub async fn push_wave(&self, t: &Turn<'_>, branches: &[String], tag: &str) -> Result<(), super::GitError> {
        self.push_wave_report(t, branches, tag).await.map(|_| ())
    }

    /// As `push_wave`, with the reason of each ref that was not pushed (`git.push`, a push kind, a hook or a no).
    pub async fn push_wave_report(&self, t: &Turn<'_>, branches: &[String], tag: &str) -> Result<Vec<String>, super::GitError> {
        let mut skipped = Vec::new();
        if t.settings().workflow.git.push == "never" {
            let refs = branches.iter().map(String::as_str).chain((!tag.is_empty()).then_some(tag));
            skipped.extend(refs.map(|r| format!("{r}: workflow.git.push = never")));
            return Ok(skipped);
        }
        for branch in branches {
            skipped.extend(self.push_ref(t, branch.clone(), false).await?);
        }
        if !tag.is_empty() {
            skipped.extend(self.push_ref(t, tag.to_string(), true).await?);
        }
        Ok(skipped)
    }

    /// The `pre_git` hooks for a wave git action; `Err` is the hook's reason.
    pub async fn pre_git(&self, t: &Turn<'_>, action: &str, args: &[&str]) -> Result<(), String> {
        self.check(t, action, args, None).await.map(|_| ())
    }

    /// One push; `Some(reason)` when the ref was not pushed.
    async fn push_ref(&self, t: &Turn<'_>, mut branch: String, is_tag: bool) -> Result<Option<String>, super::GitError> {
        let config = &t.settings().workflow.git;
        if t.cancelled() {
            return Ok(Some(format!("{branch}: cancelled")));
        }
        let kind = super::branch_kind::classify(config, &branch);
        let allowed = if is_tag { config.push_kinds.tags } else { super::branch_kind::push_allowed(config, kind) };
        if !allowed {
            let which = if is_tag { "tags" } else { kind.as_str() };
            Self::status(t, "push", &format!("{branch} skipped: workflow.git.push_kinds.{which} is false")).await;
            return Ok(Some(format!("{branch}: workflow.git.push_kinds.{which} is false")));
        }
        let reply = match self.check(t, "push", &["push", "-u", "origin", &branch], None).await {
            Ok(reply) => reply,
            Err(reason) => return Ok(Some(format!("{branch}: {reason}"))),
        };
        if let Some(renamed) = reply
            .input
            .as_ref()
            .and_then(|i| i.get("branch"))
            .and_then(|v| v.as_str())
        {
            branch = renamed.into();
        }
        if !runner::branch_name(&branch) {
            return Err(super::GitError::Refused("invalid push branch".into()));
        }
        if (config.push == "ask" || config.protect.contains(&branch))
            && t.approve(format!("push {branch} to origin"), String::new())
                .await
                == ApprovalDecision::Deny
        {
            return Ok(Some(format!("{branch}: push declined")));
        }
        self.git.push(&branch).await.map(|()| None)
    }
}

impl GitFlow for GitPolicy {
    fn plan_start<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.start(t, plan).await })
    }

    fn task_done<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
        task: &'a RoutedTask,
        r: &'a TaskReport,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if !t.settings().workflow.git.enabled
                || t.settings().workflow.git.commit != "per_task"
                || !successful(r)
                || !r.deferred.is_empty()
            {
                // A task with a deferred check waits: `plan_done` commits it once the check has passed.
                return;
            }
            let kind = self
                .plans
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&Self::key(t))
                .map(|s| s.kind.clone());
            let Some(kind) = kind else { return };
            match self
                .commit(t, plan, &task.task.write_set, &task.task.title, &kind)
                .await
            {
                Ok(true) => {
                    if let Some(s) = self
                        .plans
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get_mut(&Self::key(t))
                    {
                        s.committed = true;
                    }
                }
                Ok(false) => {}
                Err(e) => Self::error(t, e).await,
            }
        })
    }

    fn plan_done<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
        reports: &'a [TaskReport],
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let state = self
                .plans
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&Self::key(t));
            let Some(mut state) = state else { return };
            if !t.settings().workflow.git.enabled {
                return;
            }
            // A deferred check that failed or never ran leaves its task not ok: nothing is committed or pushed.
            if reports.iter().any(|r| !r.deferred.is_empty() && !successful(r)) {
                self.prune_after(t).await;
                return;
            }
            if t.settings().workflow.git.commit == "per_task" {
                for (task, _) in plan.tasks.iter().zip(reports).filter(|(_, r)| successful(r) && !r.deferred.is_empty()) {
                    match self.commit(t, plan, &task.write_set, &task.title, &state.kind).await {
                        Ok(committed) => state.committed |= committed,
                        Err(e) => Self::error(t, e).await,
                    }
                }
            }
            if t.settings().workflow.git.commit == "per_plan" {
                let paths: Vec<_> = plan
                    .tasks
                    .iter()
                    .zip(reports)
                    .filter(|(_, r)| successful(r))
                    .flat_map(|(task, _)| task.write_set.clone())
                    .collect();
                if !paths.is_empty() {
                    match self
                        .commit(t, plan, &paths, &plan.understanding, &state.kind)
                        .await
                    {
                        Ok(committed) => state.committed |= committed,
                        Err(e) => Self::error(t, e).await,
                    }
                }
            }
            if state.committed
                && let Err(e) = self.push(t).await
            {
                Self::error(t, e).await;
            }
            self.prune_after(t).await;
        })
    }
}

fn successful(r: &TaskReport) -> bool {
    r.ok && r.review.as_ref().is_none_or(|v| v.approved)
}
