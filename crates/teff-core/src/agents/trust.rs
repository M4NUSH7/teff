//! The pin over a project's agent files: a changed byte asks for approval again.

use std::path::Path;

use crate::config::{Library, ProjectRef, Result, TrustState};

/// The pin's file name in the library.
pub const AGENT_PIN: &str = "agents-trust";

/// SHA-256 over the sorted `(file name, bytes)` of the `*.toml` files of `<project_root>/.teff/agents/`; `None` when there is none.
pub fn hash(project_root: &Path) -> Option<String> {
    let _ = project_root;
    unimplemented!("45-02a: trust::hash")
}

/// `NotNeeded` with no project agent file, `Trusted` when the hash is the pin, else `NeedsApproval` with one line per file.
pub fn state(library: &Library, project: &ProjectRef) -> Result<TrustState> {
    let _ = (library, project);
    unimplemented!("45-02a: trust::state")
}

/// Pins the current hash for the project and returns it.
pub fn approve(library: &Library, project: &ProjectRef) -> Result<String> {
    let _ = (library, project);
    unimplemented!("45-02a: trust::approve")
}
