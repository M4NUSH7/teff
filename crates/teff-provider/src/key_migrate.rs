//! The one-time move of a key stored under a bare provider id to `<provider>:default`.

use std::path::Path;

use crate::keys::OsVault;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyMigration {
    pub moved: Vec<String>,
    pub conflicts: Vec<String>,
    /// `(provider id, reason)`; the reason never holds a key.
    pub failed: Vec<(String, String)>,
}

// [SOT:creds:migrate] Write `<id>:default`, read it back, then delete the legacy copy; marker only on a clean run.
pub fn migrate_default_key(vault: &OsVault, provider_ids: &[String], marker: &Path) -> Result<KeyMigration, String> {
    let _ = (vault, provider_ids, marker);
    unimplemented!()
}
