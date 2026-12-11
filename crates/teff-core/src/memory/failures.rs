//! The failures view: known failures by path, age, version and whether a later success touched the path (47-14).

use teff_store::Db;

use super::Result;

/// What the view is asked for: the paths, how many days back, the binary version and the current time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureFilter {
    /// A path ending in `/` names a folder.
    pub paths: Vec<String>,
    pub days: u32,
    pub version: Option<String>,
    pub now_ms: i64,
}

/// One failure still worth knowing about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureRow {
    /// `SESSION:TURN`.
    pub turn_key: String,
    pub tool: String,
    pub path: String,
    pub error: String,
    pub at: i64,
    pub version: Option<String>,
}

// [SOT:mem:failures] Tool facts with an error, within the window and the version, with no later success on the path.
pub fn failures_view(db: &Db, filter: &FailureFilter) -> Result<Vec<FailureRow>> {
    let _ = (db, filter);
    unimplemented!("47-14: failures_view")
}
