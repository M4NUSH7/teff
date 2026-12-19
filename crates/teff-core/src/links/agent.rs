//! The links of a helper agent, joined through its own session.

use teff_store::Db;

use super::Link;

/// The stored links of `agent:<name>:<8 hex>` and those of the work its session did.
pub fn of(db: &Db, agent: &str) -> teff_store::Result<Vec<Link>> {
    let _ = (db, agent);
    unimplemented!("54-28: the links of a helper")
}
