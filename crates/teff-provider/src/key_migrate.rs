//! The one-time move of a key stored under a bare provider id to `<provider>:default`.

use std::collections::BTreeSet;
use std::path::Path;

use crate::keys::{DEFAULT_KEY, KeyStore, KeyVault, OsVault, Secret};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyMigration {
    pub moved: Vec<String>,
    pub conflicts: Vec<String>,
    /// `(provider id, reason)`; the reason never holds a key.
    pub failed: Vec<(String, String)>,
}

// [SOT:creds:migrate] Write `<id>:default`, read it back, then delete the legacy copy; marker only on a clean run.
pub fn migrate_default_key(vault: &OsVault, provider_ids: &[String], marker: &Path) -> Result<KeyMigration, String> {
    let mut report = KeyMigration::default();
    if is_done(marker) {
        return Ok(report);
    }
    let mut seen = BTreeSet::new();
    for id in provider_ids.iter().filter(|id| seen.insert(id.as_str())) {
        let Some(legacy) = vault.legacy_get(id) else {
            continue;
        };
        match move_key(vault, id, &legacy) {
            Ok(true) => report.moved.push(id.clone()),
            Ok(false) => report.conflicts.push(id.clone()),
            Err(reason) => report.failed.push((id.clone(), reason.to_string())),
        }
    }
    if report.failed.is_empty() {
        write_marker(marker, &report)?;
    }
    Ok(report)
}

/// `false` on a conflict; a failure reason is fixed text, so it never holds a key.
fn move_key(vault: &OsVault, id: &str, legacy: &str) -> Result<bool, &'static str> {
    // `set_named` stores a key trimmed.
    let key = legacy.trim();
    match vault.get_named(id, DEFAULT_KEY) {
        Some(current) if current != key => return Ok(false),
        Some(_) => {}
        None => {
            vault
                .set_named(id, DEFAULT_KEY, &Secret::new(key))
                .map_err(|_| "the new entry could not be written")?;
            if vault.get_named(id, DEFAULT_KEY).as_deref() != Some(key) {
                return Err("the new entry did not read back as the old key");
            }
        }
    }
    vault.legacy_delete(id).map_err(|_| "the old entry could not be removed")?;
    Ok(true)
}

fn is_done(marker: &Path) -> bool {
    std::fs::read_to_string(marker)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|value| value["done"] == true)
}

/// Writes the marker through a temp file and a rename.
fn write_marker(marker: &Path, report: &KeyMigration) -> Result<(), String> {
    let body = serde_json::json!({ "done": true, "moved": report.moved, "conflicts": report.conflicts });
    let temp = marker.with_extension(format!("tmp-{}", std::process::id()));
    let written = std::fs::write(&temp, format!("{body}\n")).and_then(|()| std::fs::rename(&temp, marker));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("writing {}: {}", marker.display(), e.kind())
    })
}
