//! Index on first touch: one file indexed when the model first uses it, the rest filled in while the engine is idle.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;

use rusqlite::{OptionalExtension, params};
use teff_store::now_ms;

use super::walk::{StatFile, is_excluded, normalize_rel, stat_one, walk_stat};
use super::{CodeIndex, Result, incr, sql};

/// Meta key held while a fill is owed: the file total once walked, `?` before.
const FILL: &str = "fill";

/// A file stamped this close to its index time (nanoseconds) may have changed unseen.
const RACY_NS: i64 = 2_000_000_000;

/// A stored file's modification time and size.
type Stamp = (Option<i64>, Option<i64>);

struct FileRow {
    mtime: Option<i64>,
    size: Option<i64>,
    dirty: bool,
    indexed_at: Option<i64>,
    hash: Option<String>,
}

impl FileRow {
    fn current(&self, f: &StatFile) -> bool {
        !self.dirty
            && self.mtime == Some(f.mtime)
            && self.size == Some(f.size)
            && self.indexed_at.is_some_and(|at| (at.saturating_mul(1_000_000) - f.mtime).abs() >= RACY_NS)
    }
}

impl CodeIndex {
    // [SOT:nav:touch] Indexes `rel` now when it is admitted and not current; whether it did.
    pub fn touch(&self, rel: &str) -> Result<bool> {
        let rel = normalize_rel(rel);
        if self.off.load(Ordering::Relaxed) || Path::new(&rel).is_absolute() || rel.split('/').any(|c| c == "..") {
            return Ok(false);
        }
        let Some(file) = stat_one(&self.root, &rel, &self.opts, &self.stats) else {
            return Ok(false);
        };
        let before = self.file_row(&rel)?;
        if before.as_ref().is_some_and(|row| row.current(&file)) || is_excluded(&self.root, &rel, &self.opts) {
            return Ok(false);
        }
        self.mark(vec![rel.clone()])?;
        self.update(incr::Scope::Asked)?;
        let after = self.file_row(&rel)?.and_then(|row| row.hash);
        Ok(after.is_some() && after != before.and_then(|row| row.hash))
    }

    /// [`CodeIndex::touch`] for a tool: a failure is logged and the tool answers anyway.
    pub(crate) fn touch_logged(&self, rel: &str) {
        if let Err(e) = self.touch(rel)
            && let Some(log) = self.error_log.get()
        {
            let (rel, message) = (rel.to_string(), format!("index touch failed: {e}"));
            log.submit(move |tx| sql::log_file_error(tx, &rel, &message, now_ms()));
        }
    }

    /// Touches the file that holds the symbol `id`, when the index knows it.
    pub(crate) fn touch_id(&self, id: &str) {
        let view = self.view();
        let file = self.read(move |c| {
            Ok(c.query_row(
                "SELECT file FROM symbols WHERE view = ?1 AND id = ?2",
                params![view, id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        });
        if let Ok(Some(file)) = file {
            self.touch_logged(&file);
        }
    }

    /// Whether a file has been asked about since the handle opened; the fill starts then.
    pub(crate) fn touched(&self) -> bool {
        self.stats.load(Ordering::Relaxed) > 0
    }

    /// At session open: with `on`, a fill is owed and the state is `idle`; without, none is.
    pub(crate) fn arm_fill(&self, on: bool) -> Result<()> {
        if !on {
            return self.disarm_fill();
        }
        self.write(|tx| {
            sql::meta_set(tx, FILL, "?")?;
            sql::set_state(tx, "idle", "")
        })
    }

    fn disarm_fill(&self) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM index_meta WHERE key = ?1", params![FILL])?;
            Ok(())
        })
    }

    /// `(done, total)` files while a fill is owed; walks for the total when nothing has yet.
    pub(crate) fn filling(&self) -> Result<Option<(usize, usize)>> {
        if self.off.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(value) = self.read(|c| sql::meta_get(c, FILL))? else {
            return Ok(None);
        };
        let total = match value.parse::<usize>() {
            Ok(total) => total,
            Err(_) => self.walk_total()?.len(),
        };
        if total == 0 {
            return Ok(None);
        }
        Ok(Some((self.indexed_files()?.min(total), total)))
    }

    /// Walks the tree and records its file count for the progress note.
    fn walk_total(&self) -> Result<Vec<StatFile>> {
        let walked = walk_stat(&self.root, &self.opts, &self.stop, &self.stats)?;
        if !self.stop_requested() {
            let total = walked.len().to_string();
            self.write(move |tx| {
                tx.execute("UPDATE index_meta SET value = ?2 WHERE key = ?1", params![FILL, total])?;
                Ok(())
            })?;
        }
        Ok(walked)
    }

    /// The files the fill still has to read: those the walk finds that the index does not hold as they are.
    pub(crate) fn fill_plan(&self) -> Result<Vec<String>> {
        if self.off.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        let walked = self.walk_total()?;
        let view = self.view();
        let stored = self.read(|c| sql::stored_files(c, view, false))?;
        let held: HashMap<&str, Stamp> = stored
            .iter()
            .filter(|s| !s.dirty)
            .map(|s| (s.path.as_str(), (s.mtime, s.size)))
            .collect();
        let todo = walked
            .into_iter()
            .filter(|w| held.get(w.rel.as_str()) != Some(&(Some(w.mtime), Some(w.size))))
            .map(|w| w.rel)
            .collect();
        self.fill_state("building")?;
        Ok(todo)
    }

    /// Reads one step of the plan with the incremental build.
    pub(crate) fn fill_step(&self, rels: Vec<String>) -> Result<()> {
        self.mark(rels)?;
        self.update(incr::Scope::Asked)?;
        self.fill_state(if self.stop_requested() { "partial" } else { "building" })
    }

    /// The closing build over the whole tree: removals and late edits; the fill is then paid.
    pub(crate) fn fill_finish(&self) -> Result<()> {
        self.ensure()?;
        if self.stop_requested() {
            return Ok(());
        }
        self.disarm_fill()
    }

    /// Closes a fill that failed, so no result reports it as still running.
    pub(crate) fn fill_failed(&self) -> Result<()> {
        let stated = self.fill_state("partial");
        self.disarm_fill().and(stated)
    }

    /// What the status line shows between two steps.
    pub(crate) fn fill_state(&self, state: &'static str) -> Result<()> {
        let done = self.indexed_files()?.to_string();
        self.write(move |tx| {
            sql::set_state(tx, state, "")?;
            sql::meta_set(tx, "done", &done)?;
            if let Some(total) = sql::meta_get(tx, FILL)? {
                sql::meta_set(tx, "total", &total)?;
            }
            Ok(())
        })
    }

    fn mark(&self, rels: Vec<String>) -> Result<()> {
        let view = self.view();
        self.write(move |tx| rels.iter().try_for_each(|rel| sql::mark_dirty_path(tx, view, rel)))
    }

    fn file_row(&self, rel: &str) -> Result<Option<FileRow>> {
        let view = self.view();
        let rel = rel.to_string();
        self.read(move |c| {
            Ok(c.query_row(
                "SELECT mtime, size, dirty, indexed_at, hash FROM index_files WHERE view = ?1 AND path = ?2",
                params![view, rel],
                |r| {
                    Ok(FileRow {
                        mtime: r.get(0)?,
                        size: r.get(1)?,
                        dirty: r.get::<_, i64>(2)? != 0,
                        indexed_at: r.get(3)?,
                        hash: r.get(4)?,
                    })
                },
            )
            .optional()?)
        })
    }
}
