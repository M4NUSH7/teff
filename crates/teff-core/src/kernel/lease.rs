//! Who holds the writer lease, since when and in which process.

use teff_store::Db;

use crate::config::Settings;

/// Upserts the `kernel_lease` row of `session`.
pub fn record(_db: &Db, _session: &str, _holder: &str) -> Result<(), String> {
    Ok(())
}

/// Deletes the `kernel_lease` row of `session`.
pub fn clear(_db: &Db, _session: &str) -> Result<(), String> {
    Ok(())
}

/// Whether the process `pid` is running.
pub fn pid_alive(_pid: u32) -> bool {
    true
}

/// Releases a lease whose process is gone and returns the line that says so.
pub fn clear_stale(_db: &Db, _settings: &Settings, _session: &str) -> Option<String> {
    None
}
