//! The task runner used until `05-workflow/02-subagents` installs one: the task runs in a fresh
//! agent of the routed role with the task's write set, then the review gate decides.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_gate::plan::Plan;
use teff_gate::{Attempt, GateVerdict};

use super::{Issue, ReviewVerdict, RoutedTask, TaskReport, TaskRunner, commands_only};
use crate::agent::AgentSpec;
use crate::engine::Turn;
use crate::gate::GateBridge;
use crate::subagents::{Ledger, run_declared};
use crate::tool::{AgentInfo, WriteSet};

/// Runs each task in one agent of its routed role; remembers which declared commands succeeded.
#[derive(Default)]
pub struct DefaultRunner {
    declared: Ledger,
}

fn brief(task: &RoutedTask) -> String {
    let t = &task.task;
    let mut out = format!("Task {}: {}\n", t.id, t.title);
    let mut list = |label: &str, items: &[String]| {
        if !items.is_empty() {
            out.push_str(&format!("{label}:\n"));
            for item in items {
                out.push_str(&format!("- {item}\n"));
            }
        }
    };
    list("Steps", &t.steps);
    list("You may change only", &t.write_set);
    list("The harness runs these after you finish; do not run them", &t.commands);
    list("Verify with", &t.verification);
    list("Requirements", &t.requirements);
    if let Some(issues) = &task.fix {
        list("Fix these review issues from the last attempt", issues);
    }
    out
}

impl TaskRunner for DefaultRunner {
    fn run<'a>(&'a self, t: &'a mut Turn<'_>, _plan: &'a Plan, task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async move {
            let failed = |summary: String| TaskReport { ok: false, summary, changed: Vec::new(), review: None, gate: None, deferred: Vec::new() };
            // A task with commands and no steps or no write set needs no model call: the harness runs the commands.
            let commands_only = commands_only(&task.task);
            let mut summary = format!("the harness ran {} declared commands", task.task.commands.len());
            if !commands_only {
                let spec = AgentSpec {
                    role: task.role,
                    info: AgentInfo { role: task.role, depth: 1, writes: true, mcp: Vec::new(), skills: None },
                    session: t.session().clone(),
                    agent: None,
                    write_set: Some(Arc::new(WriteSet { entries: task.task.write_set.clone() })),
                };
                let prefix = t.agent().context().prefix().clone();
                let mut agent = t.spawn_agent(spec, prefix);
                agent.continue_seq_from(t.agent());
                let ran = agent.run(brief(task), t.io()).await;
                t.agent().continue_seq_from(&agent);
                summary = match ran {
                    Ok(outcome) if outcome.cancelled => return failed("cancelled".into()),
                    Ok(outcome) => outcome.text,
                    Err(e) => return failed(e.to_string()),
                };
            }
            let at = task.task.write_set.first().cloned().unwrap_or_else(|| task.task.id.clone());
            // Without a writer the earlier successes are skipped on a fix attempt; with one, whatever it changed may need them again.
            let skip = self.declared.skip(&task.task.id, task.attempt);
            let skip = if commands_only { skip } else { Default::default() };
            let declared = run_declared(t, task.role, &task.task.id, &task.task.commands, &skip).await;
            if t.cancelled() {
                return failed("cancelled".into());
            }
            self.declared.done(&task.task.id, &declared.ok);
            let verified = !task.task.verification.is_empty();
            let mut declared_issues = declared.issues(t, &at, verified).await;
            if let Some(why) = declared.refused {
                declared_issues.push(Issue { severity: "blocker".into(), location: at, text: why.clone() });
                let review = Some(ReviewVerdict { approved: false, issues: declared_issues });
                return TaskReport { ok: false, summary: why, changed: Vec::new(), review, gate: None, deferred: Vec::new() };
            }
            // With no verification to decide, a failed declared command fails the task.
            let blocked = !verified && !declared.failed.is_empty();
            let Some(gate) = t.get::<GateBridge>() else {
                let review = blocked.then_some(ReviewVerdict { approved: false, issues: declared_issues });
                return TaskReport { ok: !blocked, summary, changed: Vec::new(), review, gate: None, deferred: Vec::new() };
            };
            let result = gate.review(t, &task.task, Attempt::default()).await;
            let fill = t.settings().workflow.gate.fill as f32;
            let ok = result.verdict == GateVerdict::Yes && result.weight >= fill && !blocked;
            let issues = result
                .hard
                .iter()
                .filter(|c| !c.passed)
                .map(|c| ("blocker", c.detail.clone()))
                .chain(result.missing.iter().map(|m| ("major", format!("{}: {}", m.check, m.detail))))
                .chain(result.soft.iter().filter(|c| !c.passed && !result.missing.iter().any(|m| m.check == c.name && m.detail == c.detail)).map(|c| ("minor", format!("{}: {}", c.name, c.detail))))
                .map(|(severity, text)| Issue { severity: severity.into(), location: at.clone(), text })
                .collect::<Vec<Issue>>();
            TaskReport {
                ok,
                summary,
                changed: result.evidence_refs.clone(),
                review: Some(ReviewVerdict { approved: ok, issues: if ok { declared_issues } else { issues.into_iter().chain(declared_issues).collect() } }),
                gate: Some(result),
                deferred: Vec::new(),
            }
        })
    }
}
