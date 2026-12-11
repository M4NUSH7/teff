//! Typed lookups over the recall rows: the newest live record and a timeline, no model (47-11).

use teff_store::Db;

use super::Result;
use super::cards::MemCard;
use super::route::Scope;

/// In-scope records oldest first, grouped by their supersedes chain; titles only when there are many groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    pub groups: Vec<Vec<MemCard>>,
    pub titles_only: bool,
}

/// The `n` newest live in-scope records.
pub fn latest(db: &Db, scope: &Scope, n: usize) -> Result<Vec<MemCard>> {
    let _ = (db, scope, n);
    unimplemented!("47-11: latest")
}

// [SOT:mem:lookup] The in-scope records oldest first, a supersedes chain as one group.
pub fn timeline(db: &Db, scope: &Scope) -> Result<Timeline> {
    let _ = (db, scope);
    unimplemented!("47-11: timeline")
}
