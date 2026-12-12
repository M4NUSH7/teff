//! Compaction at the finest point that keeps the history valid: after a tool batch, at a model change or a checkpoint.

use serde_json::json;

use crate::agent::Agent;
use crate::engine::TurnIo;
use crate::facts::{Fact, FactKind};
use crate::lifecycle::Cut;
use crate::protocol::Event;

use super::types::PauseReason;

/// What `decide` looks at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundaryInput {
    pub used: f32,
    pub compact_at: f32,
    pub compact_hard: f32,
    pub at_checkpoint: bool,
    pub model_changed: bool,
    pub scheduled: bool,
}

/// What the boundary does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryAction {
    Nothing,
    Schedule,
    CompactNow(Cut),
}

/// Everything `apply` needs at one boundary.
pub struct BoundaryCx<'a> {
    pub agent: &'a mut Agent,
    pub io: &'a TurnIo,
    pub turn: u32,
    pub at_checkpoint: bool,
    pub model_changed: bool,
}

/// What `apply` did; `Pause` asks the call site to end the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundaryOutcome {
    Nothing,
    Scheduled,
    Compacted,
    Pause(PauseReason),
}

// [SOT:kernel:boundary] `decide` picks (hard threshold, then a scheduled cut at a boundary, then scheduling); `apply` does it.
pub fn decide(i: &BoundaryInput) -> BoundaryAction {
    if i.used >= i.compact_hard {
        BoundaryAction::CompactNow(Cut::hard())
    } else if i.scheduled && (i.at_checkpoint || i.model_changed) {
        BoundaryAction::CompactNow(Cut::soft())
    } else if !i.scheduled && i.used >= i.compact_at {
        BoundaryAction::Schedule
    } else {
        BoundaryAction::Nothing
    }
}

/// Decides for the agent's context use and rewrites its history from the log when told to.
pub async fn apply(cx: BoundaryCx<'_>) -> BoundaryOutcome {
    let BoundaryCx { agent, io, turn, at_checkpoint, model_changed } = cx;
    let shared = agent.shared().clone();
    // A model chosen during the run takes effect at a checkpoint, and a changed model compacts there.
    let model_changed = model_changed || (at_checkpoint && super::model_gate::apply_pending(&shared, io).await);
    let session = agent.session().clone();
    let role = agent.role();
    let before = agent.context_used();
    let limits = &shared.settings.config.context;
    let input = BoundaryInput {
        used: before,
        compact_at: limits.compact_at as f32,
        compact_hard: limits.compact_hard as f32,
        at_checkpoint,
        model_changed,
        scheduled: agent.boundary_scheduled(),
    };
    let cut = match decide(&input) {
        BoundaryAction::Nothing => return BoundaryOutcome::Nothing,
        BoundaryAction::Schedule => {
            agent.set_boundary_scheduled(true);
            return BoundaryOutcome::Scheduled;
        }
        BoundaryAction::CompactNow(cut) => cut,
    };
    let reason = if before >= input.compact_hard {
        "hard"
    } else if at_checkpoint {
        "checkpoint"
    } else {
        "model_change"
    };
    let window = agent
        .last_call()
        .map(|c| c.window)
        .or_else(|| shared.models.pick(role).ok().map(|p| super::window::effective_for(&shared, &p.key, &p.entry)))
        .unwrap_or(0);
    let harder = [Cut::hard(), Cut::harder(3)];
    let cuts = std::iter::once(cut).chain(harder.into_iter().filter(|c| c.keep_recent_turns < cut.keep_recent_turns));
    for cut in cuts {
        let Ok((history, originals)) = cut.rebuild_with_originals(&shared.db, &session) else {
            break;
        };
        let mut estimate = agent.context().clone();
        estimate.replace_history(history.clone());
        let tokens: u64 = estimate.breakdown().rows.iter().map(|(_, n)| n).sum();
        let after = if window == 0 { 0.0 } else { tokens as f64 / window as f64 };
        if after >= limits.compact_hard {
            continue;
        }
        // `context_used` stays high until the next reply, so a rewrite that changes nothing is not repeated.
        if agent.context().epoch() > 0 && agent.context().history() == history.as_slice() {
            agent.set_boundary_scheduled(false);
            return BoundaryOutcome::Nothing;
        }
        // A stub whose blob cannot be stored would not resolve, so the history stays whole.
        if originals.iter().any(|o| teff_store::blobs::put(&shared.db, &shared.folder, o.as_bytes()).is_err()) {
            break;
        }
        agent.context_mut().replace_history(history);
        agent.set_boundary_scheduled(false);
        let mut fact = Fact::new(FactKind::Turn);
        fact.detail = Some(json!({"compaction":{
            "before":before,"after":after,"stubs":originals.len(),"summarised_turns":0,"boundary":reason
        }}));
        shared.facts.record(&session, turn, fact);
        io.emit(Event::Status {
            role,
            task: None,
            verb: "compacted".into(),
            target: format!("{:.0}% -> {:.0}%", before * 100.0, after * 100.0),
            reason: None,
        })
        .await;
        return BoundaryOutcome::Compacted;
    }
    BoundaryOutcome::Pause(PauseReason::ContextTooLong)
}
