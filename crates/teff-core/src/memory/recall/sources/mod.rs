//! git commits and configured markdown files as recall sources (24/06).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use teff_store::Db;

use super::RecallIndex;
use crate::config::Settings;
use crate::memory::Result;

pub(crate) mod git;
pub mod history;
mod markdown;
#[allow(unused_imports)] // stub: 47-06a uses it
pub(crate) use markdown::section_slug;

/// One line per source run by `teff memory reindex`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourcesReport {
    pub lines: Vec<String>,
}

// [SOT:mem:sources] S4: session-start indexing runs in the background; the caller joins the handle after setting the cancel flag.
pub fn start_index(
    db: Arc<Db>,
    root: PathBuf,
    settings: Arc<Settings>,
) -> Option<(tokio::task::JoinHandle<()>, Arc<AtomicBool>)> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let task = runtime.spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let index = RecallIndex::new(db, settings.config.memory.recall.weights);
            reindex_stages(&index, &root, &settings, false, &stop)
        })
        .await;
    });
    Some((task, cancel))
}

/// `teff memory reindex [--full]`: rebuild the stored rows, then index external sources.
pub fn reindex_all(
    index: &RecallIndex,
    root: &Path,
    settings: &Settings,
    full: bool,
) -> Result<SourcesReport> {
    reindex_stages(index, root, settings, full, &AtomicBool::new(false))
}

/// [`reindex_all`] that returns early, between its stages, once `cancel` is set.
fn reindex_stages(
    index: &RecallIndex,
    root: &Path,
    settings: &Settings,
    full: bool,
    cancel: &AtomicBool,
) -> Result<SourcesReport> {
    let cancelled = || cancel.load(Ordering::Acquire);
    if cancelled() {
        return Ok(SourcesReport::default());
    }
    let stored = index.reindex(full)?;
    if cancelled() {
        index.db.flush()?;
        return Ok(SourcesReport { lines: vec![format!("stores: {} rows", stored.rows)] });
    }
    let mut patterns = settings.config.memory.sources.markdown.clone();
    let adr = format!(
        "{}/**/*.md",
        settings.workflow.waves.adr_dir.trim_end_matches('/')
    );
    if patterns
        .iter()
        .any(|pattern| pattern == "docs/decisions/**/*.md")
        && !patterns.contains(&adr)
    {
        patterns.push(adr);
    }
    let markdown = markdown::index(index, root, &patterns, full);
    let history = if cancelled() {
        Ok(history::HistoryReport::default())
    } else {
        let roots = history::HistoryRoots::for_project(settings.workflow.waves.adr_dir.trim_end_matches('/'));
        history::index(index, root, &roots, full)
    };
    let git = if cancelled() { Ok(0) } else { git::index(index, root, full) };
    let (markdown, skipped) = markdown?;
    let history = history?;
    let git = git?;
    index.db.flush()?;
    let mut lines = vec![format!("stores: {} rows", stored.rows), format!("markdown: {markdown} rows")];
    lines.extend(skipped.iter().map(|file| format!("markdown: skipped {file}")));
    lines.push(format!("history: {} rows", history.rows));
    lines.extend(history.skipped.iter().map(|file| format!("history: skipped {file}")));
    lines.push(format!("git: {git} rows"));
    Ok(SourcesReport { lines })
}

fn date_keys(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at)
        .map(|date| date.format("%Y-%m-%d %Y-%m").to_string())
        .unwrap_or_default()
}

pub(crate) fn stale_markdown(
    root: &Path,
    changes: &std::collections::BTreeMap<String, i64>,
) -> Vec<String> {
    markdown::stale(root, changes)
}
