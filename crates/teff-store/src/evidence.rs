//! The append-only `evidence` table: what the harness itself ran and saw.

use rusqlite::{Params, Row, params};
use sha2::{Digest, Sha256};

use crate::error::StoreError;
use crate::project::hex;
use crate::{Db, Result};

/// One command the harness ran, with the hash and the tail of its output.
#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceRow {
    pub id: String,
    pub session: String,
    pub turn: u32,
    pub milestone: Option<String>,
    pub command: String,
    pub exit_code: Option<i32>,
    pub output_sha256: String,
    pub output_blob: Vec<u8>,
    pub commit: Option<String>,
    pub started_ms: i64,
    pub finished_ms: i64,
}

impl EvidenceRow {
    /// A row for `output`, hashed whole and kept to its last `blob_cap` bytes; `id` is empty.
    #[allow(clippy::too_many_arguments)]
    pub fn from_output(
        session: &str,
        turn: u32,
        milestone: Option<&str>,
        command: &str,
        exit_code: Option<i32>,
        output: &[u8],
        blob_cap: usize,
        commit: Option<&str>,
        started_ms: i64,
        finished_ms: i64,
    ) -> EvidenceRow {
        EvidenceRow {
            id: String::new(),
            session: session.to_string(),
            turn,
            milestone: milestone.map(str::to_string),
            command: command.to_string(),
            exit_code,
            output_sha256: output_sha256(output),
            output_blob: output[output.len().saturating_sub(blob_cap)..].to_vec(),
            commit: commit.map(str::to_string),
            started_ms,
            finished_ms,
        }
    }
}

/// SHA-256 of the output as 64 lower-case hex characters.
pub fn output_sha256(output: &[u8]) -> String {
    hex(&Sha256::digest(output))
}

// [SOT:evidence:table] The one writer of the append-only evidence table.
pub fn record(db: &Db, row: &EvidenceRow) -> Result<String> {
    if row.command.is_empty() {
        return Err(StoreError::Invalid("evidence with no command".to_string()));
    }
    let sha256 = &row.output_sha256;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(StoreError::Invalid(format!("not a sha256: {sha256}")));
    }
    if row.finished_ms < row.started_ms {
        return Err(StoreError::Invalid("evidence that finished before it started".to_string()));
    }
    let mut row = row.clone();
    if row.id.is_empty() {
        row.id = crate::new_id();
    }
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO evidence
               (id, session_id, turn, milestone, command, exit_code, output_sha256, output_blob,
                commit_sha, started_ms, finished_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                row.id,
                row.session,
                row.turn,
                row.milestone,
                row.command,
                row.exit_code,
                row.output_sha256,
                row.output_blob,
                row.commit,
                row.started_ms,
                row.finished_ms
            ],
        )?;
        Ok(row.id)
    })
}

/// The rows of one session and milestone, oldest first.
pub fn rows_for(db: &Db, session: &str, milestone: &str) -> Result<Vec<EvidenceRow>> {
    select(db, "session_id = ?1 AND milestone = ?2", params![session, milestone])
}

/// Every row of one session, oldest first.
pub fn rows_of(db: &Db, session: &str) -> Result<Vec<EvidenceRow>> {
    select(db, "session_id = ?1", params![session])
}

fn select(db: &Db, filter: &str, keys: impl Params) -> Result<Vec<EvidenceRow>> {
    let sql = format!(
        "SELECT id, session_id, turn, milestone, command, exit_code, output_sha256, output_blob,
                commit_sha, started_ms, finished_ms
         FROM evidence WHERE {filter} ORDER BY started_ms, rowid"
    );
    db.read(|c| {
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(keys, from_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })
}

fn from_row(r: &Row) -> rusqlite::Result<EvidenceRow> {
    Ok(EvidenceRow {
        id: r.get(0)?,
        session: r.get(1)?,
        turn: r.get(2)?,
        milestone: r.get(3)?,
        command: r.get(4)?,
        exit_code: r.get(5)?,
        output_sha256: r.get(6)?,
        output_blob: r.get(7)?,
        commit: r.get(8)?,
        started_ms: r.get(9)?,
        finished_ms: r.get(10)?,
    })
}
