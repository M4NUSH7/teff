//! The task runner the planned turn uses: a worker or implementor subagent per task, the gate's
//! review, then an independent reviewer subagent.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateResult};
use teff_store::{ProjectRef, new_id, now_ms, rows};

use super::{Manager, SpawnRequest, SubRole, SubagentResult, returns};
use crate::contract::{Contract, ContractBook};
use crate::engine::{Turn, wait_cancel};
use crate::gate::GateBridge;
use crate::gate::runner::CHECK_TIMEOUT;
use crate::git::Git;
use crate::hooks::{HookDecision, HookEvent};
use crate::mailbox::{Mailbox, Message};
use crate::permission::{Approval, PermissionRequest, Verdict};
use crate::protocol::{
    AgentId, ApprovalDecision, CallId, Event, MessageKind, PermissionMode, Role, SessionId, TaskId, TextKind, ToolStatus,
};
use crate::run_audit::{
    ActionRow, AskerSteps, AuditInput, AuditIssue, AuditReport, IssueKind, Severity, Snapshot, Verdicts, action_of, audit,
};
use crate::session::Approvals;
use crate::tool::{Action, ActionKind, WriteSet};
use crate::workflow::{Issue, ReviewVerdict, RoutedTask, TaskReport, TaskRunner, WaveBrief, commands_only, failure_detail};

pub struct SubagentRunner {
    manager: Arc<Manager>,
    /// Files changed so far in the plan, for the `per_plan` reviewer.
    changed: Mutex<Vec<String>>,
    git: OnceLock<Option<Git>>,
    /// Ticks of the audit clock: one at each writer's start and end.
    clock: AtomicU64,
    /// Writers that finished: the tick, the agent and the lease it held.
    finished: Mutex<Vec<(u64, AgentId, WriteSet)>>,
    /// The declared commands that succeeded, per task, for its fix attempt.
    declared: Ledger,
    /// The audit's `before` snapshot per task: the first attempt's, kept by its fix attempt.
    befores: Mutex<HashMap<String, Snapshot>>,
}

/// What the audit reads about one finished task; `written` is `None` for a task with only commands.
struct Audited<'a> {
    written: Option<&'a SubagentResult>,
    task: &'a TaskPlan,
    before: &'a Snapshot,
    after: &'a Snapshot,
    claimed: &'a [String],
    gate: Option<&'a GateResult>,
    since: u64,
}

impl SubagentRunner {
    pub fn new(manager: Arc<Manager>) -> Self {
        SubagentRunner {
            manager,
            changed: Mutex::new(Vec::new()),
            git: OnceLock::new(),
            clock: AtomicU64::new(0),
            finished: Mutex::new(Vec::new()),
            declared: Ledger::default(),
            befores: Mutex::new(HashMap::new()),
        }
    }

    fn git(&self, root: &Path) -> Option<Git> {
        let open = || {
            let project = ProjectRef { id: String::new(), name: String::new(), root: root.to_path_buf(), is_git: root.join(".git").exists() };
            Git::open(root, &project)
        };
        self.git.get_or_init(open).clone()
    }

    /// Remembers the lease a finished writer held, so later audits do not blame others for its files.
    fn note_finished(&self, t: &Turn<'_>, agent: &AgentId) {
        let Some(contract) = t.get::<ContractBook>().and_then(|book| book.get(agent)) else { return };
        let end = self.clock.fetch_add(1, Ordering::SeqCst);
        self.finished.lock().unwrap_or_else(|p| p.into_inner()).push((end, agent.clone(), contract.write_lease()));
    }

    /// The deviation rows and recorded calls of the writer; the error says why they could not be read.
    async fn records(
        &self,
        t: &Turn<'_>,
        contract: &Contract,
        session: &SessionId,
        root: &Path,
    ) -> Result<(Vec<Message>, Vec<ActionRow>), String> {
        let (db, mailbox) = (t.db().clone(), t.get::<Mailbox>());
        let (parent, agent, session, root) = (contract.session.clone(), contract.agent.clone(), session.0.clone(), root.to_path_buf());
        tokio::task::spawn_blocking(move || {
            db.flush().map_err(|e| e.to_string())?;
            let calls = db.read(|c| rows::tool_calls(c, &session)).map_err(|e| e.to_string())?;
            let messages = mailbox
                .map(|m| m.recent(&parent, 500).into_iter().filter(|m| m.kind == MessageKind::Deviation && m.from == agent).collect())
                .unwrap_or_default();
            Ok((messages, calls.iter().map(|c| action_of(c, &root)).collect()))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// The audit of one finished task; `None` when its writer has no contract. Any error becomes a warning.
    async fn audit(&self, t: &Turn<'_>, run: Audited<'_>, root: &Path) -> Option<AuditReport> {
        let contract = match run.written {
            Some(written) => t.get::<ContractBook>()?.get(&written.agent)?,
            None => harness_contract(t, run.task),
        };
        let mut skips = Vec::new();
        let (deviations, actions) = match run.written {
            None => (Vec::new(), Vec::new()),
            Some(written) => match self.records(t, &contract, &written.session, root).await {
                Ok(found) => found,
                Err(why) => {
                    skips.push(AuditIssue::skipped(format!("deviations and actions not read: {why}")));
                    (Vec::new(), Vec::new())
                }
            },
        };
        let judge = t.get::<GateBridge>().map(|g| AskerSteps(g.asker().clone()));
        let verdicts = match judge {
            Some(judge) if !run.task.steps.is_empty() && !actions.is_empty() => {
                let (steps, acts) = (run.task.steps.clone(), actions.clone());
                match tokio::task::spawn_blocking(move || judge.batch(&steps, &acts)).await {
                    Ok(verdicts) => verdicts,
                    Err(e) => {
                        skips.push(AuditIssue::skipped(format!("step judge failed: {e}")));
                        Verdicts::default()
                    }
                }
            }
            _ => Verdicts::default(),
        };
        let leases = self.manager.leases();
        let me = contract.agent.clone();
        let display = self.manager.display_of(&me).unwrap_or_default();
        let (unapproved, halt) = t.get::<ContractBook>().map(|b| (b.unapproved(&me), b.halted(&me))).unwrap_or_default();
        let others: Vec<WriteSet> = {
            let done = self.finished.lock().unwrap_or_else(|p| p.into_inner());
            done.iter().filter(|(end, who, _)| *end > run.since && *who != me).map(|(_, _, set)| set.clone()).collect()
        };
        let mut report = {
            let held_by_other =
                |path: &str| leases.holder_of(path).is_some_and(|who| who != me) || others.iter().any(|set| set.allows(path));
            let input = AuditInput {
                contract: &contract,
                task: run.task,
                before: run.before,
                after: run.after,
                claimed: run.claimed,
                deviations: &deviations,
                actions: &actions,
                gate: run.gate,
                held_by_other: &held_by_other,
                agent_display: &display,
                unapproved: &unapproved,
                halt: halt.as_ref(),
            };
            audit(&input, &verdicts)
        };
        report.issues.extend(skips);
        let Some(written) = run.written else { return Some(report) };
        let (db, json, session) = (t.db().clone(), serde_json::to_string(&report).ok()?, written.session.0.clone());
        let stored = tokio::task::spawn_blocking(move || {
            db.write(move |tx| Ok(tx.execute("UPDATE subagent_runs SET audit = ?1 WHERE session_id = ?2", (json, session))?))
        })
        .await;
        if !matches!(stored, Ok(Ok(1))) {
            report.issues.push(AuditIssue::skipped("the audit report was not stored"));
        }
        Some(report)
    }

    /// The agent's result, or `None` when the turn is cancelled first (the agent runs on).
    async fn agent(&self, t: &Turn<'_>, req: SpawnRequest) -> Option<SubagentResult> {
        self.agent_in(t, req, None).await
    }

    /// `agent` with the unit worktree the agent reads, when the task works in one.
    async fn agent_in(&self, t: &Turn<'_>, req: SpawnRequest, read_root: Option<PathBuf>) -> Option<SubagentResult> {
        let cx = self.manager.cx_of(t);
        let cx = match read_root {
            Some(root) => cx.reading(root),
            None => cx,
        };
        let mut pending = self.manager.submit(cx, req);
        let mut cancel = t.io().cancel_rx();
        tokio::select! {
            result = pending.wait() => Some(result),
            () = wait_cancel(&mut cancel) => {
                pending.abandon(&self.manager);
                None
            }
        }
    }
}

/// The contract the audit holds a commands-only task to: its write set, with no agent behind it.
fn harness_contract(t: &Turn<'_>, task: &TaskPlan) -> Contract {
    Contract {
        agent: AgentId(format!("harness-{}", task.id)),
        session: t.session().clone(),
        task: Some(TaskId(task.id.clone())),
        intent: task.title.clone(),
        write_set: task.write_set.clone(),
        tools: Vec::new(),
        acceptance: task.verification.clone(),
        grants: Vec::new(),
        resolved: None,
        deviation: None,
    }
}

fn goal(task: &RoutedTask) -> String {
    let t = &task.task;
    let mut out = format!("task {}: {}", t.id, t.title);
    if !t.steps.is_empty() {
        out.push_str(&format!(". steps: {}", t.steps.join("; ")));
    }
    if let Some(fix) = &task.fix {
        out.push_str(&format!(". fix these review issues: {}", fix.join("; ")));
    }
    out
}

fn absolute(root: &Path, files: &[String]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|f| {
            let p = Path::new(f);
            if p.is_absolute() { p.to_path_buf() } else { root.join(p) }
        })
        .collect()
}

/// The subagent's `gate_touched` facts, re-recorded under the planned turn's session for this
/// task, so the gate's review sees what the subagent changed.
fn share_touches(t: &Turn<'_>, from: &SessionId, task: &str) {
    for stored in t.facts().for_session(from).unwrap_or_default() {
        let Some(mut detail) = stored.fact.detail.clone() else { continue };
        let Some(touch) = detail.get_mut("gate_touched") else { continue };
        touch["task"] = json!(task);
        let mut fact = stored.fact.clone();
        fact.detail = Some(detail);
        t.facts().record(t.session(), t.number(), fact);
    }
}

/// An audit issue as a review issue: a blocker stays one, a warning is minor.
fn audit_issue(issue: &AuditIssue) -> Issue {
    let severity = if issue.severity == Severity::Blocker { "blocker" } else { "minor" };
    Issue { severity: severity.into(), location: issue.location.clone(), text: format!("audit: {}", issue.text) }
}

/// A file the writer reported, relative to the project when it lies inside it.
fn relative(root: &Path, file: &str) -> String {
    let path = Path::new(file);
    let inside = path.is_absolute().then(|| path.strip_prefix(root).ok()).flatten();
    inside.map_or_else(|| file.to_string(), |rel| rel.to_string_lossy().replace('\\', "/"))
}

/// The gate's failed checks as review issues.
fn gate_issues(result: &GateResult, at: &str) -> Vec<Issue> {
    result
        .hard
        .iter()
        .filter(|c| !c.passed)
        .map(|c| ("blocker", c.detail.clone()))
        .chain(result.missing.iter().map(|m| ("major", format!("{}: {}", m.check, m.detail))))
        .chain(
            result
                .soft
                .iter()
                .filter(|c| !c.passed && !result.missing.iter().any(|m| m.check == c.name && m.detail == c.detail))
                .map(|c| ("minor", format!("{}: {}", c.name, c.detail))),
        )
        .map(|(severity, text)| Issue { severity: severity.into(), location: at.to_string(), text })
        .collect()
}

/// The task's verification commands that failed, when they are the only failure: the gate's hard failures and the audit's blockers.
fn deferrable(gate: &GateResult, audit: Option<&AuditReport>, task: &TaskPlan) -> Vec<String> {
    let failed = gate.hard.iter().filter(|c| !c.passed).count();
    let named = |c: &teff_gate::result::CheckOutcome| c.name == "verification" && c.task.as_deref().is_none_or(|t| t == task.id);
    let outcomes: Vec<_> = gate.hard.iter().filter(|c| named(c)).collect();
    let commands: Vec<String> = task
        .verification
        .iter()
        .enumerate()
        .filter(|(i, _)| !outcomes.get(*i).is_some_and(|c| c.passed))
        .map(|(_, c)| c.clone())
        .collect();
    let only = failed == commands.len() && gate.hard.iter().all(|c| c.passed || named(c));
    let blockers_match = audit.is_none_or(|r| {
        r.issues
            .iter()
            .filter(|i| i.severity == Severity::Blocker)
            .all(|i| i.kind == IssueKind::AcceptanceFailed && commands.contains(&i.location))
    });
    if only && blockers_match { commands } else { Vec::new() }
}

fn verdict_of(ret: &Value) -> ReviewVerdict {
    let issues = ret
        .get("issues")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|i| {
                    let field = |k: &str| i.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
                    Issue { severity: field("severity"), location: field("location"), text: field("text") }
                })
                .collect()
        })
        .unwrap_or_default();
    ReviewVerdict { approved: ret.get("approved").and_then(Value::as_bool).unwrap_or(false), issues }
}

// [SOT:review:minor-passes] a rejection whose issues are all minor passes; a rejection with no issues, or an unknown or empty severity, stays a rejection
fn minor_only(v: &mut ReviewVerdict) -> bool {
    let weighty = |i: &Issue| !i.severity.trim().eq_ignore_ascii_case("minor");
    if v.approved || v.issues.is_empty() || v.issues.iter().any(weighty) {
        return false;
    }
    v.approved = true;
    true
}

/// What the declared commands did: those that succeeded, and those that ran and failed, with their detail.
#[derive(Default)]
pub(crate) struct DeclaredRun {
    pub ok: Vec<String>,
    pub failed: Vec<(String, String)>,
    /// Why the run stopped early: a command was refused, or the turn was cancelled.
    pub refused: Option<String>,
    /// Every command that ran, with exit code, hash and output.
    pub ran: Vec<crate::gate::runner::Detailed>,
}

impl DeclaredRun {
    /// One warning line per failed command; a minor issue, or a blocker when no verification ran to decide.
    pub(crate) async fn issues(&self, t: &Turn<'_>, at: &str, verified: bool) -> Vec<Issue> {
        let severity = if verified { "minor" } else { "blocker" };
        let mut issues = Vec::new();
        for (command, detail) in &self.failed {
            let text = format!("declared command failed: {command}: {detail}");
            t.io().emit(Event::Text { kind: TextKind::Finding, text: format!("warning: {text}"), done: true }).await;
            issues.push(Issue { severity: severity.into(), location: at.to_string(), text });
        }
        issues
    }
}

/// The declared commands that succeeded on an earlier attempt of each task, so a fix attempt runs only the rest.
#[derive(Default)]
pub(crate) struct Ledger(Mutex<HashMap<String, HashSet<String>>>);

impl Ledger {
    /// The commands to skip on this attempt; the first attempt starts the task afresh.
    pub(crate) fn skip(&self, task: &str, attempt: u32) -> HashSet<String> {
        let mut map = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if attempt <= 1 {
            map.remove(task);
            return HashSet::new();
        }
        map.get(task).cloned().unwrap_or_default()
    }

    pub(crate) fn done(&self, task: &str, ok: &[String]) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).entry(task.to_string()).or_default().extend(ok.iter().cloned());
    }
}

/// The `tool_calls` row a shell call writes, under the planned turn's session.
fn log_declared(t: &Turn<'_>, input: &Value, status: ToolStatus, approval: &str, content: &str, exit_code: Option<i64>, started: Instant) {
    let row = rows::ToolCall {
        id: new_id(),
        session_id: t.session().0.clone(),
        message_id: None,
        turn: i64::from(t.number()),
        tool: "shell".into(),
        server: None,
        input: input.to_string(),
        output: Some(content.to_string()),
        blob: None,
        status: crate::engine::enum_str(&status),
        approval: Some(approval.to_string()),
        exit_code,
        duration_ms: Some(started.elapsed().as_millis() as i64),
        created_at: now_ms(),
    };
    t.db().submit(move |tx| rows::insert_tool_call(tx, &row));
}

// [SOT:workflow:run-declared] The harness runs every declared command in order, each through the hooks and the permission policy.
pub(crate) async fn run_declared(t: &Turn<'_>, role: Role, task: &str, commands: &[String], skip: &HashSet<String>) -> DeclaredRun {
    run_declared_with_timeout(t, role, task, commands, skip, CHECK_TIMEOUT).await
}

// The same, with the caller's deadline for each command in place of `CHECK_TIMEOUT`.
pub(crate) async fn run_declared_with_timeout(t: &Turn<'_>, role: Role, task: &str, commands: &[String], skip: &HashSet<String>, timeout: Duration) -> DeclaredRun {
    let root = t.shared().root.clone();
    let mut done = DeclaredRun::default();
    if let Err(why) = run_each(t, role, task, commands, skip, &mut done, (root.clone(), root, timeout)).await {
        done.refused = Some(why);
    }
    done
}

// The same, run in `root`: a unit's worktree under `git.isolation = "worktree"`.
pub(crate) async fn run_declared_in(t: &Turn<'_>, role: Role, task: &str, commands: &[String], skip: &HashSet<String>, root: PathBuf) -> DeclaredRun {
    run_declared_at(t, role, task, commands, skip, root.clone(), root).await
}

// The same, run in the folder `run` while the permission check and its paths use `policy` (a folder outside the project, such as the revert worktree).
pub(crate) async fn run_declared_at(t: &Turn<'_>, role: Role, task: &str, commands: &[String], skip: &HashSet<String>, run: PathBuf, policy: PathBuf) -> DeclaredRun {
    let mut done = DeclaredRun::default();
    if let Err(why) = run_each(t, role, task, commands, skip, &mut done, (run, policy, CHECK_TIMEOUT)).await {
        done.refused = Some(why);
    }
    done
}

async fn run_each(
    t: &Turn<'_>,
    role: Role,
    task: &str,
    commands: &[String],
    skip: &HashSet<String>,
    done: &mut DeclaredRun,
    (run, policy, timeout): (PathBuf, PathBuf, Duration),
) -> Result<(), String> {
    let (shared, io) = (t.shared(), t.io());
    for original in commands.iter().map(|c| c.trim()).filter(|c| !c.is_empty() && !skip.contains(*c)) {
        if t.cancelled() {
            return Err("cancelled".into());
        }
        let started = Instant::now();
        let pre = shared
            .hooks
            .fire(&HookEvent::PreTool {
                session: t.session().clone(),
                turn: t.number(),
                call: CallId(new_id()),
                role,
                tool: "shell".into(),
                input: json!({ "command": original }),
            })
            .await;
        let input = pre.input.clone().unwrap_or_else(|| json!({ "command": original }));
        let command = input.get("command").and_then(Value::as_str).map(str::trim).filter(|c| !c.is_empty()).unwrap_or(original);
        let refuse = |why: &str| {
            log_declared(t, &input, ToolStatus::Denied, "deny", &format!("denied: {why}"), None, started);
            format!("declared command refused: {original}: {why}")
        };
        if pre.decision == Some(HookDecision::Deny) {
            return Err(refuse(pre.reason.as_deref().unwrap_or("denied by a hook")));
        }
        let mut action = Action::new(ActionKind::Shell, format!("run {}", crate::tools::short(command)));
        action.command = Some(command.to_string());
        action.source_command = Some(original.to_string());
        action.paths.push(policy.clone());
        let actions = [action];
        let req = PermissionRequest {
            tool: "shell",
            input: &input,
            actions: &actions,
            role,
            mode: t.mode(),
            root: &policy,
            write_set: None,
            hook: pre.decision,
        };
        let approval = match shared.permissions.check_in(&t.session().0, &req).await {
            Verdict::Allow { by } => by,
            Verdict::Deny { reason } => return Err(refuse(&reason)),
            Verdict::Ask { .. } if io.approvals() == Approvals::DenyAll => {
                if t.mode() != PermissionMode::Auto || pre.decision == Some(HookDecision::Ask) {
                    return Err(refuse("no one to approve (headless)"));
                }
                Approval::Mode
            }
            Verdict::Ask { reason } => {
                let decision = io.ask(None, actions[0].display.clone(), reason).await;
                if io.cancelled() {
                    log_declared(t, &input, ToolStatus::Cancelled, "deny", "cancelled by user", None, started);
                    return Err("cancelled".into());
                }
                shared.permissions.observe(&req, decision);
                match decision {
                    ApprovalDecision::AllowOnce => Approval::AllowOnce,
                    ApprovalDecision::AllowAlways => {
                        shared.permissions.remember(&req);
                        Approval::AllowAlways
                    }
                    ApprovalDecision::Deny => return Err(refuse("denied by user")),
                }
            }
        };
        let status = Event::Status {
            role,
            task: Some(TaskId(task.to_string())),
            verb: "running".into(),
            target: crate::tools::short(command),
            reason: None,
        };
        io.emit(status).await;
        let ran = crate::gate::runner::run_detailed_with_timeout(command, &run, io, timeout).await;
        if io.cancelled() {
            log_declared(t, &input, ToolStatus::Cancelled, approval.as_str(), "cancelled", None, started);
            return Err("cancelled".into());
        }
        let run = ran.run.clone();
        done.ran.push(ran);
        let (status, exit_code, content, error) = if run.ok {
            done.ok.push(original.to_string());
            (ToolStatus::Ok, Some(0), run.tail.clone(), None)
        } else {
            let detail = failure_detail(&run);
            done.failed.push((original.to_string(), detail.clone()));
            (ToolStatus::Failed, None, detail.clone(), Some(detail))
        };
        log_declared(t, &input, status, approval.as_str(), &content, exit_code.map(i64::from), started);
        let size = content.len() as u64;
        let post = HookEvent::PostTool {
            session: t.session().clone(),
            turn: t.number(),
            call: CallId(new_id()),
            role,
            tool: "shell".into(),
            input: input.clone(),
            status,
            exit_code,
            summary: Some(crate::tools::short(command)),
            error,
            paths: Vec::new(),
            touched: Vec::new(),
            bytes_before: Some(size),
            bytes_after: Some(size),
            compression: None,
        };
        shared.hooks.fire(&post).await;
    }
    Ok(())
}

/// What the reviewer is shown besides the code: the task's command results, the repo and the files that are gone.
struct Evidence<'a> {
    task: &'a TaskPlan,
    declared: &'a DeclaredRun,
    gate: Option<&'a GateResult>,
    repo: String,
    removed: Vec<String>,
}

/// One command's result for the reviewer: ok (exit 0), or failed with the reason.
fn outcome_text(ok: Option<bool>, detail: &str) -> String {
    match ok {
        Some(true) => "ok, exit 0".into(),
        Some(false) => format!("failed: {}", crate::tools::short(detail)),
        None => "not run in this attempt".into(),
    }
}

impl Evidence<'_> {
    fn command(&self, command: &str) -> String {
        let failed = self.declared.failed.iter().find(|(c, _)| c.trim() == command.trim());
        let ok = if failed.is_some() { Some(false) } else { self.declared.ok.iter().any(|c| c.trim() == command.trim()).then_some(true) };
        outcome_text(ok, failed.map_or("", |(_, d)| d.as_str()))
    }

    fn check(&self, i: usize) -> String {
        let named = |c: &&teff_gate::result::CheckOutcome| c.name == "verification" && c.task.as_deref().is_none_or(|t| t == self.task.id);
        let found = self.gate.and_then(|g| g.hard.iter().filter(named).nth(i));
        outcome_text(found.map(|c| c.passed), found.map_or("", |c| c.detail.as_str()))
    }
}

// [SOT:review:evidence] The reviewer's goal lists the checks and commands with results, the repo line and the removed files.
fn reviewer_goal(scope: &str, tasks: &[&TaskPlan], later: &[TaskPlan], seen: &Evidence<'_>) -> String {
    let mut goal = format!("review {scope} against: {}", requirements(tasks));
    let commands: Vec<String> = tasks
        .iter()
        .flat_map(|t| {
            let own = t.id == seen.task.id;
            t.commands.iter().map(move |c| (own, c))
        })
        .map(|(own, c)| if own { format!("{c} ({})", seen.command(c)) } else { c.clone() })
        .collect();
    if !commands.is_empty() {
        goal.push_str(&format!("; the harness ran: {}", commands.join(", ")));
    }
    let checks: Vec<String> = seen.task.verification.iter().enumerate().map(|(i, c)| format!("{c} ({})", seen.check(i))).collect();
    if !checks.is_empty() {
        goal.push_str(&format!("; checks: {}", checks.join(", ")));
    }
    goal.push_str(&format!("; {}", seen.repo));
    for path in &seen.removed {
        goal.push_str(&format!("; removed: {path}"));
    }
    if !later.is_empty() {
        let named: Vec<String> = later.iter().map(|t| format!("{}: {}", t.id, t.title)).collect();
        goal.push_str(&format!("; later tasks in this plan do this, so do not judge it here: {}", named.join("; ")));
    }
    goal
}

/// `git repo: yes, HEAD <short sha>` (or `no commits`), or `git repo: no`.
async fn repo_line(root: &Path) -> String {
    if !root.ancestors().any(|p| p.join(".git").exists()) {
        return "git repo: no".into();
    }
    let root = root.to_path_buf();
    let head = tokio::task::spawn_blocking(move || {
        let out = std::process::Command::new("git").arg("-C").arg(&root).args(["rev-parse", "--short", "HEAD"]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
    })
    .await
    .ok()
    .flatten();
    head.map_or_else(|| "git repo: yes, no commits".into(), |sha| format!("git repo: yes, HEAD {sha}"))
}

/// The reviewer's files that exist, and the entries that do not exist; when all are dropped, the write set that exists.
fn reviewer_files(root: &Path, files: &[String], write_sets: &[String]) -> (Vec<PathBuf>, Vec<String>) {
    let at = |f: &String| absolute(root, std::slice::from_ref(f))[0].clone();
    // A directory or other non-file that exists is neither context nor removed.
    let (kept, removed): (Vec<String>, Vec<String>) = files.iter().filter(|f| !at(f).exists() || at(f).is_file()).cloned().partition(|f| at(f).is_file());
    let mut context = absolute(root, &kept);
    if context.is_empty() {
        context = absolute(root, write_sets).into_iter().filter(|p| p.is_file()).collect();
    }
    (context, removed.iter().map(|f| relative(root, f)).collect())
}

/// The reviewer's own failure, as the text of the issue; the pipeline does not spend a fix attempt on it.
const REVIEWER_ERROR: &str = "reviewer error, no verdict";

impl SubagentRunner {
    // [SOT:review:reviewer-error] The pipeline matches the reviewer's own failure by this text.
    pub(crate) const REVIEWER_ERROR: &'static str = REVIEWER_ERROR;
}

fn requirements(tasks: &[&TaskPlan]) -> String {
    tasks.iter().flat_map(|t| t.requirements.iter().cloned()).collect::<Vec<_>>().join("; ")
}

impl TaskRunner for SubagentRunner {
    fn run<'a>(&'a self, t: &'a mut Turn<'_>, plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        self.run_ref(t, plan, task)
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn run_shared<'a>(&'a self, t: &'a Turn<'_>, plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        self.run_ref(t, plan, task)
    }

    // One reviewer reads the wave diff against each task's spec; its issues come back to the wave engine.
    fn review_wave<'a>(&'a self, t: &'a Turn<'_>, brief: &'a WaveBrief) -> BoxFuture<'a, Option<Result<Vec<Issue>, String>>> {
        Box::pin(async move {
            let root = t.shared().root.clone();
            let write_sets: Vec<String> = brief.tasks.iter().flat_map(|p| p.write_set.iter().cloned()).collect();
            let (context, removed) = reviewer_files(&root, &brief.files, &write_sets);
            let goal = wave_goal(brief, &removed, &repo_line(&root).await);
            let request = SpawnRequest { role: SubRole::Reviewer, task: None, goal, context, write_set: Vec::new(), checks: Vec::new(), commands: Vec::new(), agent: None };
            let Some(reviewed) = self.agent(t, request).await else { return Some(Err("cancelled".into())) };
            match reviewed.ret.as_ref().filter(|_| reviewed.ok) {
                Some(ret) => Some(Ok(verdict_of(ret).issues)),
                None => Some(Err(reviewed.summary.clone())),
            }
        })
    }
}

/// The reviewer's goal for a wave: the diff base, each task's spec and what the gate found.
fn wave_goal(brief: &WaveBrief, removed: &[String], repo: &str) -> String {
    let mut goal = format!("review wave {}: the wave diff is every change since commit {}", brief.wave, brief.base_sha);
    for t in &brief.tasks {
        goal.push_str(&format!("; task {}: {}; requires: {}; verified by: {}; may change: {}", t.id, t.title, t.requirements.join(", "), t.verification.join(", "), t.write_set.join(", ")));
    }
    if !brief.gate.is_empty() {
        goal.push_str(&format!("; the wave gate ran: {}", brief.gate.join(", ")));
    }
    if !brief.files.is_empty() {
        goal.push_str(&format!("; changed: {}", brief.files.join(", ")));
    }
    goal.push_str(&format!("; {repo}"));
    for path in removed {
        goal.push_str(&format!("; removed: {path}"));
    }
    goal
}

impl SubagentRunner {
    fn run_ref<'a>(&'a self, t: &'a Turn<'_>, plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            let failed = |summary: String| TaskReport { ok: false, summary, changed: Vec::new(), review: None, gate: None, deferred: Vec::new() };
            if t.cancelled() {
                return failed("cancelled".into());
            }
            let unit_root = crate::tool::unit_root_for(t.session(), &task.task.write_set);
            let root = unit_root.clone().unwrap_or_else(|| t.shared().root.clone());
            let id = task.task.id.clone();
            if plan.tasks.first().is_some_and(|f| f.id == id) && task.attempt == 1 {
                self.changed.lock().unwrap_or_else(|p| p.into_inner()).clear();
            }

            let role = if task.role == Role::Implementor { SubRole::Implementor } else { SubRole::Worker };
            // A task with commands and no steps or no write set has no writer and no reviewer call.
            let commands_only = commands_only(&task.task);
            let audit_on = t.settings().workflow.agents.audit && t.get::<ContractBook>().is_some();
            let git = if audit_on { self.git(&root) } else { None };
            let since = self.clock.fetch_add(1, Ordering::SeqCst);
            // The first attempt's snapshot stays, so a violation of that attempt is still seen on the fix attempt.
            let kept = if task.attempt > 1 { self.befores.lock().unwrap_or_else(|p| p.into_inner()).get(&id).cloned() } else { None };
            let before = match (audit_on, kept) {
                (false, _) => None,
                (true, Some(kept)) => Some(kept),
                (true, None) => {
                    let taken = Snapshot::take(git.as_ref(), &root).await;
                    self.befores.lock().unwrap_or_else(|p| p.into_inner()).insert(id.clone(), taken.clone());
                    Some(taken)
                }
            };
            // The first attempt's base stays for the fix attempts, like the snapshot above.
            if task.attempt == 1 && let Some(gate) = t.get::<GateBridge>() {
                gate.begin_task(&id).await;
            }
            let written = if commands_only {
                None
            } else {
                let request = SpawnRequest {
                    role,
                    task: Some(TaskId(id.clone())),
                    goal: goal(task),
                    context: absolute(&root, &task.task.files),
                    write_set: task.task.write_set.clone(),
                    checks: task.task.verification.clone(),
                    commands: task.task.commands.clone(),
                    agent: None,
                };
                let Some(written) = self.agent(t, request).await else { return failed("cancelled".into()) };
                if audit_on {
                    self.note_finished(t, &written.agent);
                }
                if !written.ok {
                    return failed(written.summary);
                }
                Some(written)
            };
            let touched = written.as_ref().and_then(|w| w.ret.as_ref()).map(returns::files_changed).unwrap_or_default();
            if let Some(written) = &written {
                share_touches(t, &written.session, &id);
            }

            let at = task.task.write_set.first().cloned().unwrap_or_else(|| id.clone());
            // A fix attempt skips the commands that succeeded only when its writer changed no file.
            let skip = self.declared.skip(&id, task.attempt);
            let skip = if touched.is_empty() { skip } else { HashSet::new() };
            let declared = run_declared_in(t, task.role, &id, &task.task.commands, &skip, root.clone()).await;
            if t.cancelled() {
                return failed("cancelled".into());
            }
            self.declared.done(&id, &declared.ok);
            let verified = !task.task.verification.is_empty();
            let mut declared_issues = declared.issues(t, &at, verified).await;
            let refused = declared.refused.clone();
            if let Some(why) = &refused {
                declared_issues.push(Issue { severity: "blocker".into(), location: at.clone(), text: why.clone() });
            }
            // The snapshot follows the commands, so a file a command changes is audited like the writer's own.
            let after = if audit_on { Some(Snapshot::take(git.as_ref(), &root).await) } else { None };
            let (gate_result, gate_ok) = match t.get::<GateBridge>() {
                _ if refused.is_some() => (None, false),
                Some(gate) => {
                    let result = gate.review(t, &task.task, Attempt::default()).await;
                    // [SOT:gate:review-advisory] a yes passes whatever its weight; below fill it only warns
                    let ok = GateBridge::review_passes(&result);
                    let items: Vec<String> = gate_issues(&result, &at).into_iter().map(|i| i.text).collect();
                    GateBridge::advise_doubts(t, &result, &id, &items).await;
                    (Some(result), ok)
                }
                None => (None, true),
            };
            let issues = match &gate_result {
                Some(r) if !gate_ok => gate_issues(r, &at),
                _ => Vec::new(),
            };
            let changed = if touched.is_empty() {
                gate_result.as_ref().map(|r| r.evidence_refs.clone()).unwrap_or_default()
            } else {
                touched.clone()
            };

            let per_plan = t.settings().workflow.review.when == "per_plan";
            // In wave mode the wave gate and the wave's reviewer take over the checks and the review.
            let waved = crate::workflow::waves::qualifies(plan, &t.settings().workflow.waves);
            let per_wave = waved && t.settings().workflow.review.when == "per_wave";
            let last = plan.tasks.last().is_some_and(|l| l.id == id);
            let later = plan.tasks.iter().position(|p| p.id == id).map_or(&[][..], |i| &plan.tasks[i + 1..]);
            let (review_files, review_tasks): (Vec<String>, Vec<&TaskPlan>) = {
                let mut all = self.changed.lock().unwrap_or_else(|p| p.into_inner());
                for f in &changed {
                    if !all.contains(f) {
                        all.push(f.clone());
                    }
                }
                if per_plan { (all.clone(), plan.tasks.iter().collect()) } else { (changed.clone(), vec![&task.task]) }
            };
            let review_wanted = refused.is_none() && !per_wave && if per_plan { last } else { !commands_only };

            let report = match (&before, &after) {
                (Some(before), Some(after)) => {
                    let claimed: Vec<String> = touched.iter().map(|f| relative(&root, f)).collect();
                    let run = Audited {
                        written: written.as_ref(),
                        task: &task.task,
                        before,
                        after,
                        claimed: &claimed,
                        gate: gate_result.as_ref(),
                        since,
                    };
                    self.audit(t, run, &root).await
                }
                _ => None,
            };

            let mut verdict = if review_wanted {
                let scope = if per_plan {
                    review_tasks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>().join(", ")
                } else {
                    id.clone()
                };
                let write_sets: Vec<String> = review_tasks.iter().flat_map(|p| p.write_set.iter().cloned()).collect();
                let (context, removed) = reviewer_files(&root, &review_files, &write_sets);
                let seen = Evidence { task: &task.task, declared: &declared, gate: gate_result.as_ref(), repo: repo_line(&root).await, removed };
                let request = SpawnRequest {
                    role: SubRole::Reviewer,
                    task: Some(TaskId(id.clone())),
                    goal: reviewer_goal(&scope, &review_tasks, if per_plan { &[] } else { later }, &seen),
                    context,
                    write_set: Vec::new(),
                    checks: task.task.verification.clone(),
                    commands: Vec::new(),
                    agent: None,
                };
                // A reviewer that errors runs once more; the fix attempt is for the writer's faults only.
                let mut returned = None;
                let mut why = String::new();
                for _ in 0..2 {
                    if t.cancelled() {
                        return failed("cancelled".into());
                    }
                    let Some(reviewed) = self.agent_in(t, request.clone(), unit_root.clone()).await else { return failed("cancelled".into()) };
                    match reviewed.ret.as_ref().filter(|_| reviewed.ok) {
                        Some(ret) => {
                            returned = Some(ret.clone());
                            break;
                        }
                        None => why = reviewed.summary.clone(),
                    }
                }
                match returned {
                    Some(ret) => {
                        let mut v = verdict_of(&ret);
                        if minor_only(&mut v) {
                            let lines: Vec<String> = v.issues.iter().map(|i| format!("review (minor): {} {}: {}", i.severity, i.location, i.text)).collect();
                            t.io().emit(Event::Text { kind: TextKind::Finding, text: lines.join("\n"), done: true }).await;
                        }
                        v.issues.extend(issues);
                        v
                    }
                    None => {
                        let mut v = ReviewVerdict { approved: false, issues };
                        v.issues.push(Issue { severity: "blocker".into(), location: at, text: format!("{REVIEWER_ERROR}: the reviewer returned nothing valid: {why}") });
                        v
                    }
                }
            } else {
                ReviewVerdict { approved: gate_ok, issues }
            };

            // With no verification to decide, a failed declared command fails the task.
            if !verified && !declared.failed.is_empty() {
                verdict.approved = false;
            }
            verdict.issues.extend(declared_issues);
            let mut summary = written.map_or_else(|| format!("the harness ran {} declared commands", task.task.commands.len()), |w| w.summary);
            if let Some(report) = &report {
                verdict.issues.extend(report.issues.iter().map(audit_issue));
                let blockers: Vec<&AuditIssue> = report.issues.iter().filter(|i| i.severity == Severity::Blocker).collect();
                if let Some(first) = blockers.first() {
                    summary = format!("audit: {} blockers ({})\n{summary}", blockers.len(), first.text);
                }
            }
            // [SOT:workflow:deferred-check] an approved early task whose only failure is its own check passes; the check runs after the last task
            // The reviewer's approval counts only where a reviewer ran; elsewhere the gate's checks are what is deferred.
            let deferred = match (!last && !waved && refused.is_none() && (verdict.approved || !review_wanted), gate_result.as_ref()) {
                (true, Some(gate)) => deferrable(gate, report.as_ref(), &task.task),
                _ => Vec::new(),
            };
            if !deferred.is_empty() {
                verdict.approved = true;
            }
            for command in &deferred {
                let text = format!("task {id}: its check failed; it runs again after the last task: {command}");
                t.io().emit(Event::Text { kind: TextKind::Finding, text, done: true }).await;
            }
            TaskReport {
                ok: !deferred.is_empty() || (gate_ok && verdict.approved && report.as_ref().is_none_or(|r| r.ok)),
                summary,
                changed,
                review: Some(verdict),
                gate: gate_result,
                deferred,
            }
        })
    }
}
