//! Why a commit was made: candidates from the project's records, and a decision model that picks among them.

use teff_gate::ask::Asker;
use teff_store::Db;

use crate::config::ReasonsConfig;

/// A recorded memory that may explain one commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    /// The one line shown to the model and to the user.
    pub header: String,
    pub symbols: Vec<String>,
    pub paths: Vec<String>,
    pub keywords: Vec<String>,
    pub at: i64,
}

/// What asking about one commit did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub links: usize,
    /// Answers naming something that was not a candidate.
    pub dropped: usize,
    pub tokens: u64,
}

/// What one pass over the commits without a reason did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Commits that got their subject as the reason, with nothing sent.
    pub recorded: usize,
    pub asked: usize,
    pub dropped: usize,
    pub tokens: u64,
}

// [SOT:history:candidates] At most six records that may explain `commit`, found without a model.
pub fn candidates(_memory: &Db, _code: &Db, _commit: &str) -> teff_store::Result<Vec<Candidate>> {
    unimplemented!("54-20: find candidates")
}

// [SOT:history:ask] Asks which candidates explain `commit` and keeps the answers as inferred links.
pub fn ask(_memory: &Db, _code: &Db, _asker: &Asker, _commit: &str, _candidates: &[Candidate]) -> teff_store::Result<Asked> {
    unimplemented!("54-20: ask for the reason")
}

/// Every commit still without a reason, within the limits of `[history.reasons]`.
pub fn pass(_memory: &Db, _code: &Db, _asker: Option<&Asker>, _cfg: &ReasonsConfig, _yes_above: f64) -> teff_store::Result<Pass> {
    Ok(Pass::default())
}
