//! The check stage: the harness runs the declared commands itself and keeps one evidence row per command.

use teff_store::evidence::EvidenceRow;

use crate::config::Checks;
use crate::engine::Turn;
use crate::gate::runner::Detailed;
use crate::git::runner::Git;
use crate::protocol::{Event, Role};
use crate::subagents::run_declared;
use crate::tools::cut::cut;

use super::types::{CheckOutcome, KernelState, Milestone, PauseReason, Size};

/// Characters of a failing command's output that go back to the writer.
const TAIL_CHARS: usize = 1500;

// [SOT:kernel:check] The commands a size runs: declared checks for Small and Medium, the milestone commands for Large.
pub fn commands_for(size: Size, milestone: &Milestone, checks: &Checks) -> Vec<String> {
    let declared: Vec<Option<&String>> = match size {
        Size::Small => vec![checks.typecheck.as_ref(), checks.lint.as_ref()],
        Size::Medium => vec![checks.typecheck.as_ref(), checks.lint.as_ref(), checks.test.as_ref()],
        Size::Large => milestone.commands.iter().map(Some).collect(),
    };
    let mut commands: Vec<String> = Vec::new();
    for command in declared.into_iter().flatten().map(|c| c.trim()) {
        if !command.is_empty() && !commands.iter().any(|c| c == command) {
            commands.push(command.to_string());
        }
    }
    commands
}

// [SOT:kernel:check] Runs `commands_for` through the declared runner and writes one evidence row per command that ran.
pub async fn run(t: &Turn<'_>, st: &KernelState, milestone: &Milestone) -> CheckOutcome {
    let settings = t.settings();
    let commands = commands_for(st.size, milestone, &settings.workflow.checks);
    if commands.is_empty() {
        let text = "no check commands declared".to_string();
        t.io().emit(Event::StatusNote { key: "check".into(), text }).await;
        return CheckOutcome::Passed;
    }
    let commit = head(t).await;
    let done = run_declared(t, Role::Implementor, &milestone.id, &commands, &Default::default()).await;
    let cap = settings.workflow.kernel.evidence_blob_kib as usize * 1024;
    for (index, ran) in done.ran.iter().enumerate() {
        let row = EvidenceRow {
            id: String::new(),
            session: st.session.clone(),
            turn: t.number(),
            milestone: Some(milestone.id.clone()),
            // The declared command, not the hook's rewrite of it.
            command: commands.get(index).cloned().unwrap_or_else(|| ran.run.command.clone()),
            exit_code: ran.exit_code,
            output_sha256: ran.sha256.clone(),
            output_blob: ran.blob[ran.blob.len().saturating_sub(cap)..].to_vec(),
            commit: commit.clone(),
            started_ms: ran.started_ms,
            finished_ms: ran.finished_ms,
        };
        // A check with no row proves nothing, so it cannot pass.
        if let Err(why) = super::evidence::record(t.db(), &row) {
            return CheckOutcome::Failed { tail: format!("check failed: evidence not recorded: {why}") };
        }
    }
    if let Some(tail) = done.refused {
        return CheckOutcome::Failed { tail };
    }
    match done.ran.iter().find(|ran| !ran.run.ok) {
        Some(ran) => CheckOutcome::Failed { tail: shaped(ran) },
        None => CheckOutcome::Passed,
    }
}

async fn head(t: &Turn<'_>) -> Option<String> {
    let root = &t.shared().root;
    let project = teff_store::project::discover(root).ok()?;
    let sha = Git::open(root, &project)?.run(&["rev-parse", "--verify", "HEAD"]).await.ok()?;
    Some(sha.trim().to_string()).filter(|s| !s.is_empty())
}

fn shaped(ran: &Detailed) -> String {
    let output = String::from_utf8_lossy(&ran.blob).replace("\r\n", "\n");
    let output = cut(&output, TAIL_CHARS).unwrap_or_else(|| {
        let skip = output.chars().count().saturating_sub(TAIL_CHARS);
        output.chars().skip(skip).collect()
    });
    // With no exit code (timeout, cancel, spawn error) the reason is what the writer needs.
    let (code, why) = match ran.exit_code {
        Some(code) => (code.to_string(), String::new()),
        None => ("none".to_string(), ran.run.first_error.as_deref().map(|e| format!("{e}\n")).unwrap_or_default()),
    };
    format!("check failed: {} (exit {code})\n{why}{output}", ran.run.command)
}

/// Counts a failed round in `st.check_round`; the round that reaches `max` is a pause with the failing tail.
pub fn rounds(st: &mut KernelState, outcome: CheckOutcome, max: u32) -> CheckOutcome {
    match outcome {
        CheckOutcome::Failed { tail } if st.next_check_round() >= max => CheckOutcome::Pause { reason: PauseReason::CheckFailed, text: tail },
        other => other,
    }
}
