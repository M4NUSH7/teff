//! `teff run --resume`: the latest unfinished run, made runnable, and the exit code of a run.

use teff_store::Db;

use crate::config::Settings;

use super::types::KernelState;

/// The prompt a resumed run starts with; the kernel pipeline reads it as feedback for the saved stage.
pub const RESUME_PROMPT: &str = "continue";

/// The most recently updated state whose stage is not `Done`.
pub fn latest(_db: &Db) -> Result<Option<KernelState>, String> {
    unimplemented!()
}

/// Resets what caused the pause, clears it and saves; an unpaused state is returned as it is.
pub fn prepare(_db: &Db, _settings: &Settings, _state: KernelState) -> Result<KernelState, String> {
    unimplemented!()
}

/// 1 when `failed`, else 3 when `paused`, else 0.
pub fn exit_code(_paused: Option<&str>, _failed: bool) -> i32 {
    unimplemented!()
}
