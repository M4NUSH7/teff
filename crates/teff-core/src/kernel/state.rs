//! The saved state of a run: one `kernel_state` row per session, the writer lease and the pause flag.

use rusqlite::{OptionalExtension, Row};
use teff_store::Db;

use super::types::{KernelState, PauseReason, Size, Stage};

/// The columns `from_row` reads, in its order.
const SELECT: &str = "SELECT session_id, size, stage, milestone, milestones, check_round, verify_round, \
                      budget_spent_usd, lease, paused, plan_path, last_checkpoint, seq FROM kernel_state";

fn bad(column: &str, text: &str) -> String {
    format!("bad {column} `{text}` in kernel_state.{column}")
}

/// The outer error is the database's, the inner one an unknown enum text.
fn from_row(r: &Row<'_>) -> rusqlite::Result<Result<KernelState, String>> {
    let size: String = r.get(1)?;
    let Some(size) = Size::parse(&size) else {
        return Ok(Err(bad("size", &size)));
    };
    let stage: String = r.get(2)?;
    let Some(stage) = Stage::parse(&stage) else {
        return Ok(Err(bad("stage", &stage)));
    };
    let paused = match r.get::<_, Option<String>>(9)? {
        None => None,
        Some(text) => match PauseReason::parse(&text) {
            Some(reason) => Some(reason),
            None => return Ok(Err(bad("paused", &text))),
        },
    };
    Ok(Ok(KernelState {
        session: r.get(0)?,
        size,
        stage,
        milestone: r.get(3)?,
        milestones: r.get(4)?,
        check_round: r.get(5)?,
        verify_round: r.get(6)?,
        budget_spent_usd: r.get(7)?,
        lease: r.get(8)?,
        paused,
        plan_path: r.get(10)?,
        last_checkpoint: r.get(11)?,
        seq: r.get(12)?,
    }))
}

impl KernelState {
    /// A fresh state: stage `Plan` for `Large`, `Work` otherwise; milestone 0, no lease, `seq` 0.
    pub fn new(session: &str, size: Size) -> KernelState {
        KernelState {
            session: session.to_string(),
            size,
            stage: if size == Size::Large { Stage::Plan } else { Stage::Work },
            milestone: 0,
            milestones: 0,
            check_round: 0,
            verify_round: 0,
            budget_spent_usd: 0.0,
            lease: None,
            paused: None,
            plan_path: None,
            last_checkpoint: None,
            seq: 0,
        }
    }

    // [SOT:kernel:state] Durable save of the row; returns the saved copy with `seq` raised by one.
    pub fn save(&self, db: &Db) -> Result<KernelState, String> {
        let mut saved = self.clone();
        db.write(move |tx| {
            let stored: Option<i64> = tx
                .query_row("SELECT seq FROM kernel_state WHERE session_id = ?1", [&saved.session], |r| r.get(0))
                .optional()?;
            saved.seq = stored.unwrap_or(0) + 1;
            tx.execute(
                "INSERT OR REPLACE INTO kernel_state
                   (session_id, size, stage, milestone, milestones, check_round, verify_round,
                    budget_spent_usd, lease, paused, plan_path, last_checkpoint, seq, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                rusqlite::params![
                    saved.session,
                    saved.size.as_str(),
                    saved.stage.as_str(),
                    saved.milestone,
                    saved.milestones,
                    saved.check_round,
                    saved.verify_round,
                    saved.budget_spent_usd,
                    saved.lease,
                    saved.paused.map(PauseReason::as_str),
                    saved.plan_path,
                    saved.last_checkpoint,
                    saved.seq,
                    teff_store::now_ms(),
                ],
            )?;
            Ok(saved)
        })
        .map_err(|e| e.to_string())
    }

    /// The row of `session`, `Ok(None)` when there is none; an unknown stage, size or pause text is an `Err`.
    pub fn load(db: &Db, session: &str) -> Result<Option<KernelState>, String> {
        db.read(|c| Ok(c.query_row(&format!("{SELECT} WHERE session_id = ?1"), [session], from_row).optional()?))
            .map_err(|e| e.to_string())?
            .transpose()
    }

    /// Sets the milestone, stage `Work` and both round counters to 0.
    pub fn begin_milestone(&mut self, index: u32) {
        self.milestone = index;
        self.stage = Stage::Work;
        self.check_round = 0;
        self.verify_round = 0;
    }

    /// Adds one to the check round and returns it.
    pub fn next_check_round(&mut self) -> u32 {
        self.check_round += 1;
        self.check_round
    }

    /// Adds one to the verify round and returns it.
    pub fn next_verify_round(&mut self) -> u32 {
        self.verify_round += 1;
        self.verify_round
    }

    // [SOT:kernel:lease] One writer at a time: `Err("lease held by <holder>")` for a second one.
    pub fn acquire_lease(&mut self, who: &str) -> Result<(), String> {
        match &self.lease {
            Some(holder) if holder != who => Err(format!("lease held by {holder}")),
            _ => {
                self.lease = Some(who.to_string());
                Ok(())
            }
        }
    }

    /// Clears the lease.
    pub fn release_lease(&mut self) {
        self.lease = None;
    }

    /// Sets `paused` and releases the lease.
    pub fn pause(&mut self, reason: PauseReason) {
        self.paused = Some(reason);
        self.release_lease();
    }

    /// Clears `paused`; `Err("not paused")` when it was not set.
    pub fn resume(&mut self) -> Result<(), String> {
        self.paused.take().map(|_| ()).ok_or_else(|| "not paused".to_string())
    }

    /// Loads the row, pauses it, saves it and returns the saved copy; `Err("no kernel state")` without a row.
    pub fn mark_paused(db: &Db, session: &str, reason: PauseReason) -> Result<KernelState, String> {
        let mut state = Self::load(db, session)?.ok_or_else(|| "no kernel state".to_string())?;
        state.pause(reason);
        state.save(db)
    }

    /// The row with the highest `updated_at` whose stage is not `done`.
    pub fn latest_unfinished(db: &Db) -> Result<Option<KernelState>, String> {
        let sql = format!("{SELECT} WHERE stage <> ?1 ORDER BY updated_at DESC LIMIT 1");
        db.read(|c| Ok(c.query_row(&sql, [Stage::Done.as_str()], from_row).optional()?))
            .map_err(|e| e.to_string())?
            .transpose()
    }
}
