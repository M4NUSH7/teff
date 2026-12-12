//! Agent files in three layers (bundled, global, project) with the trust pin applied to a project file's widening keys.

use std::collections::BTreeMap;
use std::path::Path;

use super::AgentDef;
use crate::config::TrustState;

/// The merged defs by name, and one line per problem or ignored key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedAgents {
    pub defs: BTreeMap<String, AgentDef>,
    pub warnings: Vec<String>,
}

/// Reads `bundled::files()`, `<home_root>/agents/` and `<project_root>/.teff/agents/`, lowest layer first; `trust` is the agents pin state.
pub fn load_all(home_root: &Path, project_root: &Path, trust: &TrustState) -> LoadedAgents {
    let _ = (home_root, project_root, trust);
    unimplemented!("45-02a: layers::load_all")
}
