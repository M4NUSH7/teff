//! Budget steering: a short instruction at 70 and 85 percent of the run budget, a pause at 100.

use teff_store::Db;

use crate::config::Settings;
use crate::engine::Shared;
use crate::lifecycle::budget;
use crate::protocol::SessionId;

use super::types::{KernelState, PauseReason};

/// Spend share at which the soft instruction starts.
pub const STEER_SOFT: f64 = 0.70;
/// Spend share at which the hard instruction starts.
pub const STEER_HARD: f64 = 0.85;

/// How much of the budget is spent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    None,
    Soft,
    Hard,
    Over,
}

// [SOT:kernel:steer] The band of `spent` against `limit`; a limit of 0 or less has none.
pub fn band(spent: f64, limit: f64) -> Band {
    if limit <= 0.0 {
        return Band::None;
    }
    if spent >= limit {
        Band::Over
    } else if spent >= STEER_HARD * limit {
        Band::Hard
    } else if spent >= STEER_SOFT * limit {
        Band::Soft
    } else {
        Band::None
    }
}

// [SOT:kernel:steer] The instruction of a band; `None` and `Over` have none.
pub fn line(band: Band) -> Option<String> {
    let text = match band {
        Band::Soft => "budget: 70% used; finish the current milestone and avoid new exploration",
        Band::Hard => "budget: 85% used; stop exploring, make the smallest change that passes the check, then end",
        Band::None | Band::Over => return None,
    };
    Some(text.into())
}

// [SOT:kernel:probe-guard] `Err("paused: <reason>")` while the kernel is on and the session must not make a model call; writes nothing.
pub fn probe_guard(db: &Db, settings: &Settings, session: &SessionId) -> Result<(), String> {
    match pause_requested(db, settings, session) {
        Some(reason) => Err(format!("paused: {}", reason.as_str())),
        None => Ok(()),
    }
}

/// The line for the session's spend; `None` when the kernel is off or the budget cannot be read.
pub fn steer_line(shared: &Shared, session: &SessionId) -> Option<String> {
    if !shared.settings.workflow.kernel.enabled {
        return None;
    }
    let state = budget::state(&shared.db, session, &shared.settings).ok()?;
    line(band(state.spent_usd, state.limit_usd?))
}

// [SOT:kernel:pause] The reason a run must end at the next tool boundary: the saved kernel state first, then the budget ledger.
pub fn pause_requested(db: &Db, settings: &Settings, session: &SessionId) -> Option<PauseReason> {
    if !settings.workflow.kernel.enabled {
        return None;
    }
    // An unreadable kernel state falls through to the ledger, so it cannot hide a budget pause.
    if let Ok(Some(KernelState { paused: Some(reason), .. })) = KernelState::load(db, &session.0) {
        return Some(reason);
    }
    let state = budget::state(db, session, settings).ok()?;
    let over = state.limit_usd.is_some_and(|limit| band(state.spent_usd, limit) == Band::Over);
    (state.paused || over).then_some(PauseReason::Budget)
}
