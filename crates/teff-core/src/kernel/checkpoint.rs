//! The checkpoint stage: evidence is checked, the work is committed, the plan is ticked and one fact is kept.

use std::path::Path;

use serde_json::{Value, json};
use teff_gate::plan::Plan;

use crate::engine::Turn;
use crate::facts::{Fact, FactKind};
use crate::git::GitPolicy;
use crate::protocol::Event;

use super::evidence::{self, EvidenceRow};
use super::plan_file;
use super::types::{CheckpointRecord, KernelState, Milestone, RevertOutcome, VerifyOutcome};

/// The newest row of `milestone` and `command`; a later row is the one that counts.
fn latest<'a>(rows: &'a [EvidenceRow], milestone: &str, command: &str) -> Option<&'a EvidenceRow> {
    rows.iter()
        .filter(|row| row.milestone.as_deref() == Some(milestone) && row.command.trim() == command.trim())
        .max_by_key(|row| row.started_ms)
}

/// The acceptance commands of `milestone` whose latest row in `rows` is not an exit code 0.
pub fn missing_evidence(rows: &[EvidenceRow], milestone: &Milestone) -> Vec<String> {
    milestone
        .commands
        .iter()
        .filter(|command| {
            latest(rows, &milestone.id, command).is_none_or(|row| row.exit_code != Some(0))
        })
        .cloned()
        .collect()
}

// [SOT:kernel:checkpoint] Refuses without a passing row per command and a failing revert row; then commits, ticks the plan and records the fact.
pub async fn run(
    t: &Turn<'_>,
    st: &KernelState,
    milestone: &Milestone,
    plan_path: &Path,
    revert: RevertOutcome,
    verify: &VerifyOutcome,
) -> Result<CheckpointRecord, String> {
    let rows = evidence::rows_for(t.db(), &t.session().0, &milestone.id)?;
    let missing = missing_evidence(&rows, milestone);
    if let Some(command) = missing.first() {
        return Err(format!("checkpoint refused: no passing evidence for {command}"));
    }
    if let RevertOutcome::NotFailing { files } = &revert {
        return Err(format!(
            "checkpoint refused: {} pass without the change",
            files.join(", ")
        ));
    }
    let evidence_ids: Vec<String> = milestone
        .commands
        .iter()
        .filter_map(|command| latest(&rows, &milestone.id, command).map(|row| row.id.clone()))
        .collect();
    let mut note = String::new();
    if milestone.commands.is_empty() {
        note = "no check commands declared".into();
    }
    if let RevertOutcome::Skipped(reason) = &revert {
        note = if note.is_empty() {
            reason.clone()
        } else {
            format!("{note}; {reason}")
        };
    }
    let minor = match verify {
        VerifyOutcome::Approved { minor } => minor.clone(),
        _ => Vec::new(),
    };
    let commit = match t.get::<GitPolicy>() {
        Some(policy) => {
            policy
                .checkpoint(t, &Plan::default(), &milestone.write_set, &milestone.title, "")
                .await?
        }
        None => None,
    };
    let ticked = std::fs::read_to_string(plan_path)
        .map_err(|e| format!("read {}: {e}", plan_path.display()))
        .and_then(|text| plan_file::tick(&text, &milestone.id))
        .and_then(|ticked| {
            let temp = plan_path.with_extension("md.tmp");
            std::fs::write(&temp, &ticked)
                .and_then(|()| std::fs::rename(&temp, plan_path))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&temp);
                    format!("write {}: {e}", plan_path.display())
                })
        });
    // The commit exists, so a tick that fails is a note and not an error.
    if let Err(why) = ticked {
        let text = format!("plan file not ticked: {why}");
        t.io().emit(Event::StatusNote { key: "checkpoint".into(), text }).await;
    }
    let record = CheckpointRecord {
        milestone: st.milestone,
        commit,
        evidence_ids,
        minor,
        rejected: Vec::new(),
        note,
    };
    let minor: Vec<Value> = record
        .minor
        .iter()
        .map(|finding| {
            json!({
                "severity": finding.severity.as_str(),
                "file": finding.file,
                "line": finding.line,
                "claim": finding.claim,
                "evidence": finding.evidence,
            })
        })
        .collect();
    let mut fact = Fact::new(FactKind::Turn);
    fact.detail = Some(json!({"checkpoint": {
        "milestone": record.milestone,
        "commit": record.commit,
        "evidence_ids": record.evidence_ids,
        "minor": minor,
        "rejected": record.rejected,
        "note": record.note,
    }}));
    t.facts().record(t.session(), t.number(), fact);
    t.io()
        .emit(Event::StatusNote {
            key: "checkpoint".into(),
            text: format!(
                "{} {}",
                milestone.id,
                record.commit.as_deref().unwrap_or("none")
            ),
        })
        .await;
    Ok(record)
}
