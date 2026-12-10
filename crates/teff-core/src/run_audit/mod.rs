//! The after-run audit: what a writer did against its task contract (ADR 0015, decision D12).

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use teff_gate::plan::TaskPlan;
use teff_gate::result::GateResult;
use teff_store::rows::ToolCall;

use crate::config::schema::Enforce;
use crate::contract::{Contract, Halt, UnapprovedNote};
use crate::mailbox::Message;
use crate::protocol::{Decision, MessageKind};

pub mod snapshot;
pub mod steps;

pub use snapshot::Snapshot;
pub use steps::{AskerSteps, Verdicts};

const LOCKFILES: &[&str] = &["Cargo.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "go.sum", "poetry.lock"];
const MAX_STEPS: usize = 10;
const TEXT_MAX: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Blocker,
    Warn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    OutsideWriteSet,
    DeniedDeviationRan,
    ApprovedDeviation,
    StepNotCarriedOut,
    ClaimedNotChanged,
    AcceptanceFailed,
    AuditSkipped,
    NoReason,
    UnapprovedDeviation,
    Stopped,
    Killed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditIssue {
    pub severity: Severity,
    pub kind: IssueKind,
    /// The file, command or step the issue is about.
    pub location: String,
    pub text: String,
}

impl AuditIssue {
    pub fn warn(kind: IssueKind, location: impl Into<String>, text: impl Into<String>) -> Self {
        AuditIssue { severity: Severity::Warn, kind, location: location.into(), text: text.into() }
    }

    pub fn skipped(text: impl Into<String>) -> Self {
        Self::warn(IssueKind::AuditSkipped, "audit", text)
    }

    fn blocker(kind: IssueKind, location: impl Into<String>, text: impl Into<String>) -> Self {
        AuditIssue { severity: Severity::Blocker, kind, location: location.into(), text: text.into() }
    }
}

/// One recorded tool call of the writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRow {
    pub tool: String,
    pub target: String,
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditReport {
    /// False exactly when a blocker exists.
    pub ok: bool,
    pub issues: Vec<AuditIssue>,
    pub touched: Vec<String>,
    /// Ids of the approved deviation rows.
    pub deviations: Vec<i64>,
}

pub struct AuditInput<'a> {
    pub contract: &'a Contract,
    pub task: &'a TaskPlan,
    pub before: &'a Snapshot,
    pub after: &'a Snapshot,
    /// `files_changed` of the typed return.
    pub claimed: &'a [String],
    /// This agent's deviation rows.
    pub deviations: &'a [Message],
    pub actions: &'a [ActionRow],
    pub gate: Option<&'a GateResult>,
    /// True when another agent's lease covers the path.
    pub held_by_other: &'a dyn Fn(&str) -> bool,
    /// The agent's display id (`W-A12F`), named in the deviation issues; empty when unknown.
    pub agent_display: &'a str,
    /// What the agent attempted without approval, from the contract book.
    pub unapproved: &'a [UnapprovedNote],
    /// The stop or kill verdict the gate gave the agent.
    pub halt: Option<&'a Halt>,
}

/// Says whether the recorded actions carry out a plan step; `None` when unknown.
pub trait StepJudge: Send + Sync {
    fn carried_out(&self, step: &str, actions: &[ActionRow]) -> Option<bool>;
}

// [SOT:audit:report] Files, deviations, acceptance, steps and claims of one writer rolled into one report; no I/O.
pub fn audit(inp: &AuditInput<'_>, steps: &dyn StepJudge) -> AuditReport {
    let mut issues = Vec::new();
    let mut touched = Vec::new();
    if inp.before.git && inp.after.git {
        touched = inp.after.changed_since(inp.before).into_iter().filter(|p| !(inp.held_by_other)(p)).collect();
        outside(inp, &touched, &mut issues);
    } else {
        issues.push(AuditIssue::skipped("file checks skipped: no readable git snapshot before and after the run"));
    }
    let deviations = deviation_issues(inp, &touched, &mut issues);
    reasons(inp, &mut issues);
    acceptance(inp, &mut issues);
    plan_steps(inp, steps, &mut issues);
    if inp.before.git && inp.after.git {
        claimed(inp, &touched, &mut issues);
    }
    let ok = !issues.iter().any(|i| i.severity == Severity::Blocker);
    AuditReport { ok, issues, touched, deviations }
}

fn outside(inp: &AuditInput<'_>, touched: &[String], issues: &mut Vec<AuditIssue>) {
    for path in touched.iter().filter(|p| !inp.contract.allows_write(p)) {
        let name = path.rsplit('/').next().unwrap_or(path);
        let text = format!("{path} changed outside the write set; no approved deviation");
        issues.push(if LOCKFILES.contains(&name) {
            AuditIssue::warn(IssueKind::OutsideWriteSet, path, text)
        } else {
            AuditIssue::blocker(IssueKind::OutsideWriteSet, path, text)
        });
    }
}

/// The paths and action a deviation row names, from its detail JSON.
fn detail_of(m: &Message) -> (Vec<String>, Option<String>) {
    let detail: Option<Value> = m.detail.as_deref().and_then(|d| serde_json::from_str(d).ok());
    let paths = detail
        .as_ref()
        .and_then(|d| d.get("paths"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let action = detail.as_ref().and_then(|d| d.get("action")).and_then(Value::as_str).map(str::to_string);
    (paths, action)
}

/// Pushes the denied-but-ran blockers and the approved warnings; returns the approved ids.
fn deviation_issues(inp: &AuditInput<'_>, touched: &[String], issues: &mut Vec<AuditIssue>) -> Vec<i64> {
    let mut approved = Vec::new();
    for m in inp.deviations.iter().filter(|m| m.kind == MessageKind::Deviation && m.from == inp.contract.agent) {
        let (paths, action) = detail_of(m);
        let denied = m.default_applied || matches!(m.decision, Some(Decision::Deny | Decision::Adjust));
        if denied {
            let how = if m.default_applied { "defaulted" } else if m.decision == Some(Decision::Adjust) { "adjusted" } else { "denied" };
            for path in paths.iter().filter(|p| touched.contains(p) && !inp.contract.allows_write(p)) {
                let text = format!("#{} was {how} but {path} changed anyway: {}", m.id, cut(&m.subject, TEXT_MAX));
                issues.push(AuditIssue::blocker(IssueKind::DeniedDeviationRan, path, text));
            }
        } else if m.decision == Some(Decision::Approve) {
            let target = paths.first().cloned().or(action).unwrap_or_else(|| cut(&m.subject, TEXT_MAX));
            let by = m.decided_by.map_or("unknown", |b| b.as_str());
            issues.push(AuditIssue::warn(IssueKind::ApprovedDeviation, &target, format!("#{} {target} by {by}", m.id)));
            approved.push(m.id);
        }
    }
    approved
}

/// Reason-less and unapproved deviations, and the stop or kill that followed, by the agent's display id.
fn reasons(inp: &AuditInput<'_>, issues: &mut Vec<AuditIssue>) {
    let who = if inp.agent_display.is_empty() { inp.contract.agent.0.clone() } else { inp.agent_display.to_string() };
    let policy = inp.contract.deviation;
    let wants_reason = policy.is_some_and(|p| p.require_reason != Enforce::Off);
    for m in inp.deviations.iter().filter(|m| m.kind == MessageKind::Deviation && m.from == inp.contract.agent) {
        let has_reason = m.detail.as_deref().and_then(|d| serde_json::from_str::<Value>(d).ok()).and_then(|d| d.get("has_reason").and_then(Value::as_bool));
        if wants_reason && has_reason == Some(false) {
            let text = format!("{who}: #{} asked with no reason: {}", m.id, cut(&m.subject, TEXT_MAX));
            issues.push(AuditIssue::warn(IssueKind::NoReason, cut(&m.subject, TEXT_MAX), text));
        }
    }
    for note in inp.unapproved {
        let (kind, extra) = if note.no_reason { (IssueKind::NoReason, " (no reason given)") } else { (IssueKind::UnapprovedDeviation, "") };
        issues.push(AuditIssue::warn(kind, cut(&note.what, TEXT_MAX), format!("{who}: unapproved deviation: {}{extra}", cut(&note.what, TEXT_MAX))));
    }
    if let Some(halt) = inp.halt {
        let kind = if halt.kill { IssueKind::Killed } else { IssueKind::Stopped };
        issues.push(AuditIssue::blocker(kind, inp.contract.agent.0.clone(), format!("{who} {}", halt.summary())));
    }
}

fn acceptance(inp: &AuditInput<'_>, issues: &mut Vec<AuditIssue>) {
    let commands = &inp.contract.acceptance;
    if commands.is_empty() {
        return;
    }
    let Some(gate) = inp.gate else {
        issues.push(AuditIssue::skipped("acceptance was not run: no gate result"));
        return;
    };
    let outcomes: Vec<_> = gate
        .hard
        .iter()
        .filter(|c| c.name == "verification" && c.task.as_deref().is_none_or(|t| t == inp.task.id))
        .collect();
    for (i, command) in commands.iter().enumerate() {
        if !outcomes.get(i).is_some_and(|c| c.passed) {
            let text = format!("acceptance command failed or did not run: {command}");
            issues.push(AuditIssue::blocker(IssueKind::AcceptanceFailed, command, text));
        }
    }
}

fn plan_steps(inp: &AuditInput<'_>, steps: &dyn StepJudge, issues: &mut Vec<AuditIssue>) {
    if inp.actions.is_empty() {
        return;
    }
    for step in inp.task.steps.iter().take(MAX_STEPS) {
        if steps.carried_out(step, inp.actions) == Some(false) {
            let text = format!("no recorded action carries out this step: {step}");
            issues.push(AuditIssue::warn(IssueKind::StepNotCarriedOut, cut(step, TEXT_MAX), text));
        }
    }
}

fn claimed(inp: &AuditInput<'_>, touched: &[String], issues: &mut Vec<AuditIssue>) {
    for raw in inp.claimed {
        let path = raw.replace('\\', "/");
        let path = path.trim_start_matches("./");
        let missing = inp.after.files.get(path).is_none_or(|h| h == "gone");
        if missing && !touched.iter().any(|t| t == path) {
            issues.push(AuditIssue::warn(IssueKind::ClaimedNotChanged, path, format!("{path} was reported changed but is not")));
        }
    }
}

/// Characters cut to `max`.
pub fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The call as an action row; a path outside the project shows as `<outside>`.
pub fn action_of(call: &ToolCall, root: &Path) -> ActionRow {
    let input: Value = serde_json::from_str(&call.input).unwrap_or(Value::Null);
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let target = match (text("command"), text("path")) {
        (Some(command), _) => cut(command.trim(), TEXT_MAX),
        (None, Some(path)) => project_path(path, root),
        (None, None) => String::new(),
    };
    ActionRow { tool: call.tool.clone(), target, ok: call.status == "ok" }
}

fn project_path(path: &str, root: &Path) -> String {
    let p = Path::new(path);
    let rel = if p.is_absolute() { p.strip_prefix(root).ok().map(Path::to_path_buf) } else { Some(p.to_path_buf()) };
    match rel {
        Some(rel) if !rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) => {
            cut(&rel.to_string_lossy().replace('\\', "/"), TEXT_MAX)
        }
        _ => "<outside>".into(),
    }
}
