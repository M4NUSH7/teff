//! Reloads the workflow files at the start of a user turn when one changed, never in the middle of a turn.

use std::path::Path;
use std::sync::Mutex;

use crate::config::{ProjectRef, TeffHome};
use crate::engine::Shared;
use crate::protocol::Event;

/// The files of one session and the fingerprint of what was last read.
pub struct ReloadState {
    pub home: TeffHome,
    pub project: ProjectRef,
    pub fingerprint: Mutex<String>,
}

impl ReloadState {
    /// The state of a session that starts now; the unit stores the start-up fingerprint here.
    pub fn new(home: TeffHome, project: ProjectRef) -> Self {
        ReloadState { home, project, fingerprint: Mutex::new(String::new()) }
    }
}

/// What one boundary did: the settings were reloaded (`problem` is `None`) or the load failed and the old ones stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reloaded {
    pub preset: String,
    /// Up to five changed keys; empty after a failed load.
    pub keys: Vec<String>,
    pub problem: Option<String>,
}

impl Reloaded {
    /// The `Event::Status` the turn start shows: `reloaded` or `reload failed`.
    pub fn event(&self) -> Event {
        let _ = self;
        unimplemented!()
    }
}

// [SOT:workflow:reload] SHA-256 over the sorted `(path, bytes)` of the workflow files of the home and the project.
pub fn fingerprint(home_root: &Path, project_root: &Path) -> String {
    let _ = (home_root, project_root);
    unimplemented!()
}

/// Compares the fingerprint with the stored one; a change reloads the settings once, an equal one costs one hash.
pub fn at_boundary(shared: &Shared, state: &ReloadState) -> Option<Reloaded> {
    let _ = (shared, state);
    unimplemented!()
}
