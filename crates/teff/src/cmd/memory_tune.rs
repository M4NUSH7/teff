//! `teff memory eval --tune`: recall weight search on half the set, validated on the other half (24/09).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_core::memory::eval::{EvalSet, tune_weights};
use teff_core::memory::recall::RecallIndex;
use teff_core::session;
use teff_store::{Db, TeffHome};

/// The chosen weights and both halves' scores, as a table or JSON.
pub fn tune(set: Option<PathBuf>, json: bool, home: &TeffHome, launch: &Path) -> Result<String, String> {
    let prepared = session::prepare_in(home.clone(), launch).map_err(|e| e.to_string())?;
    let file = set.unwrap_or_else(|| prepared.project.root.join("benchmarks/memory/questions.toml"));
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let questions = EvalSet::parse(&text).map_err(|e| e.at(&file.display().to_string()))?;
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).map_err(|e| e.to_string())?);
    let defaults = prepared.settings.config.memory.recall.weights;
    let index = RecallIndex::new(db, defaults);
    let report = tune_weights(&questions, &index, defaults).map_err(|e| e.to_string())?;
    if json {
        serde_json::to_string(&report).map(|s| s + "\n").map_err(|e| e.to_string())
    } else {
        Ok(report.render())
    }
}
