//! `teff run --resume`: the latest unfinished run, made runnable, and the exit code of a run.

use teff_store::Db;

use crate::config::Settings;
use crate::lifecycle::budget;
use crate::protocol::{Event, SessionId};

use super::types::{KernelState, PauseReason};

/// The prompt a resumed run starts with; the kernel pipeline reads it as feedback for the saved stage.
pub const RESUME_PROMPT: &str = "continue";

/// The most recently updated state whose stage is not `Done`.
pub fn latest(db: &Db) -> Result<Option<KernelState>, String> {
    KernelState::latest_unfinished(db)
}

// [SOT:kernel:resume] Resets what caused the pause, clears it and saves; an unpaused state is returned as it is.
pub fn prepare(db: &Db, settings: &Settings, mut state: KernelState) -> Result<KernelState, String> {
    match state.paused {
        None => return Ok(state),
        Some(PauseReason::Budget) => {
            let amount = settings.workflow.budget.session_usd;
            budget::extend_and_resume_with(db, &SessionId(state.session.clone()), amount, amount).map_err(|e| e.to_string())?;
        }
        Some(PauseReason::CheckFailed) => state.check_round = 0,
        Some(PauseReason::VerifyRounds) => state.verify_round = 0,
        Some(PauseReason::ContextTooLong | PauseReason::Failure) => {}
    }
    state.resume()?;
    state.save(db)
}

// [SOT:run:exit-blocked] The one exit code mapping of a run: 4 when blocked, else 1 failed, 3 paused, 0 done.
pub fn exit_code(paused: Option<&str>, failed: bool, blocked: bool) -> i32 {
    if blocked {
        return 4;
    }
    match (failed, paused) {
        (true, _) => 1,
        (false, Some(_)) => 3,
        (false, None) => 0,
    }
}

/// The refused actions of a headless run: whether it is blocked, and the line that says so.
#[derive(Default)]
pub struct Blocked {
    denied: usize,
    first: Option<String>,
    succeeded: bool,
}

impl Blocked {
    /// Takes one event of the run.
    pub fn see(&mut self, event: &Event) {
        match event {
            Event::Denied { action, .. } => {
                self.denied += 1;
                if self.first.is_none() {
                    self.first = Some(action.clone());
                }
                self.succeeded = false;
            }
            Event::ToolFinished {
                status: crate::protocol::ToolStatus::Ok,
                ..
            } => self.succeeded = true,
            _ => {}
        }
    }

    /// `not done: <n> actions were denied (<first command>)`; `None` when the run is not blocked.
    pub fn line(&self) -> Option<String> {
        if self.denied == 0 || self.succeeded {
            return None;
        }
        let first = self.first.as_deref().unwrap_or("");
        Some(format!("not done: {} actions were denied ({first})", self.denied))
    }
}
