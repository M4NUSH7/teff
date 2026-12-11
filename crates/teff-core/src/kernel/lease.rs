//! Who holds the writer lease, since when and in which process.

use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local};
use rusqlite::OptionalExtension;
use teff_store::Db;

use crate::config::Settings;

use super::types::KernelState;

// [SOT:kernel:lease-record] Upserts the `kernel_lease` row of `session` with this process and the time.
pub fn record(db: &Db, session: &str, holder: &str) -> Result<(), String> {
    let (session, holder) = (session.to_string(), holder.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT OR REPLACE INTO kernel_lease (session_id, holder, started_ms, pid) VALUES (?1, ?2, ?3, ?4)",
            (session, holder, teff_store::now_ms(), i64::from(std::process::id())),
        )?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Deletes the `kernel_lease` row of `session`.
pub fn clear(db: &Db, session: &str) -> Result<(), String> {
    let session = session.to_string();
    db.write(move |tx| {
        tx.execute("DELETE FROM kernel_lease WHERE session_id = ?1", [session])?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// Whether the process `pid` is running.
#[cfg(not(windows))]
pub fn pid_alive(pid: u32) -> bool {
    // `ps` also sees other users' processes; a `ps` that cannot be started proves nothing, so the process counts as running.
    let status = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    !matches!(status, Ok(status) if !status.success())
}

/// Whether the process `pid` is running.
#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]).output();
    // Only a successful run without the pid as a whole quoted CSV field proves the process is gone.
    !matches!(output, Ok(out) if out.status.success() && !String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")))
}

// [SOT:kernel:lease-record] Releases a lease whose process is gone and returns the line that says so.
pub fn clear_stale(db: &Db, settings: &Settings, session: &str) -> Option<String> {
    if !settings.workflow.kernel.enabled {
        return None;
    }
    let mut state = KernelState::load(db, session).ok()??;
    let holder = state.lease.clone()?;
    let (pid, started_ms) = db
        .read(|c| {
            Ok(c.query_row("SELECT pid, started_ms FROM kernel_lease WHERE session_id = ?1", [session], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?)
        })
        .ok()??;
    if pid_alive(pid) {
        return None;
    }
    state.release_lease();
    state.save(db).ok()?;
    // A row that stays behind is harmless: the next `record` replaces it.
    let _ = clear(db, session);
    let started = DateTime::<Local>::from(SystemTime::UNIX_EPOCH + Duration::from_millis(started_ms.max(0) as u64));
    Some(format!("stale lease of {holder} cleared (process {pid} started {} is gone)", started.format("%H:%M")))
}
