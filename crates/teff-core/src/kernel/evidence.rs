//! The kernel's view of the append-only `evidence` table written by `teff_store::evidence`.

use teff_store::Db;

pub use teff_store::evidence::EvidenceRow;

// [SOT:kernel:evidence] Adapter over the 41-08 evidence table (seam S3).
/// Appends one row and returns its id.
pub fn record(db: &Db, row: &EvidenceRow) -> Result<String, String> {
    teff_store::evidence::record(db, row).map_err(|e| e.to_string())
}

/// The rows of one session and milestone, oldest first.
pub fn rows_for(db: &Db, session: &str, milestone: &str) -> Result<Vec<EvidenceRow>, String> {
    teff_store::evidence::rows_for(db, session, milestone).map_err(|e| e.to_string())
}
