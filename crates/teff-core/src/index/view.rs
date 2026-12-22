//! A view: the files of one checkout, as paths and blob ids.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rusqlite::{OptionalExtension, Transaction, params};
use teff_store::now_ms;

use super::facts;
use super::full::{self, FileSnap};
use super::gitblob;
use super::incr;
use super::parse_cache::{EXTRACTOR_VERSION, Extraction, extract_cached, key};
use super::sql::{self, StoredFile, WriteFile};
use super::walk::{StatFile, abs, read_if_accepted, walk_stat};
use super::{CodeIndex, Edge, Lang, Result};

/// Up to this many changed files a filled view is updated in place; past it the view is written anew.
const FEW_FILES: usize = 200;

/// Parsed facts are written in groups of this many files, so a stopped build continues from them.
const GROUP_FILES: usize = 256;

/// What one refresh writes.
enum Rows {
    All(
        Vec<WriteFile>,
        Vec<Edge>,
        Vec<(String, BTreeSet<String>)>,
        Vec<(String, Vec<(u32, String)>)>,
        usize,
        Vec<incr::Rejected>,
    ),
    Few(Vec<String>, Vec<incr::Parsed>, Vec<incr::Rejected>),
}

/// What one reconcile did: blobs parsed, blobs served from `facts`, per-view rows replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewCounts {
    pub parsed: usize,
    pub reused: usize,
    pub replaced: usize,
}

// [SOT:index:view] Brings the session's view to the files of its checkout.
pub fn reconcile(index: &CodeIndex) -> Result<ViewCounts> {
    let counts = refresh(index)?;
    if let Some(memory) = index.memory() {
        crate::memory::stale::check(memory, index.db(), index.root());
    }
    Ok(counts)
}

/// Finds or makes the `views` row of the checkout at `index.root()` and sets the session's view.
pub(crate) fn attach(index: &CodeIndex) -> Result<()> {
    let root = index.root().to_string_lossy().to_string();
    let found: Option<i64> = {
        let root = root.clone();
        index.read(move |c| {
            Ok(c.query_row("SELECT id FROM views WHERE root = ?1", [root], |r| r.get(0))
                .optional()?)
        })?
    };
    let id = match found {
        Some(id) => id,
        None => {
            let insert = root.clone();
            let select = root.clone();
            index.write(move |tx| {
                tx.execute(
                    "INSERT OR IGNORE INTO views (root, at) VALUES (?1, ?2)",
                    params![insert, now_ms()],
                )?;
                Ok(tx.query_row("SELECT id FROM views WHERE root = ?1", [&select], |r| r.get(0))?)
            })?
        }
    };
    index.set_view(id);
    Ok(())
}

/// The `index_meta` key of what the rows of `view` were written under.
fn stamp_key(view: i64) -> String {
    format!("view_rows:{view}")
}

/// What decides the rows of an unchanged file: the extractor and the `[index]` options.
fn stamp(index: &CodeIndex) -> String {
    format!("{} {EXTRACTOR_VERSION} {:?} {:?}", sql::SCHEMA, index.opts.exclude, index.opts.languages)
}

fn drop_view(tx: &Transaction, view: i64) -> teff_store::Result<()> {
    tx.execute("DELETE FROM index_meta WHERE key = ?1", [stamp_key(view)])?;
    tx.execute("DELETE FROM tags WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_mentions WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM edges WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM symbols WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_files WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM view_files WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM views WHERE id = ?1", [view])?;
    Ok(())
}

/// A file whose blob has no stored facts.
struct Unparsed {
    blob: String,
    lang: Lang,
    path: String,
}

/// What a worker thread made of one [`Unparsed`] file.
struct Fresh {
    blob: String,
    lang: Lang,
    extraction: Extraction,
    /// The parse cache held the content, so nothing was parsed.
    cached: bool,
}

/// The threads that parse `files` files.
fn parse_threads(files: usize) -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get).min(8).min(files)
}

/// Reads and extracts one group on several threads; the results keep the order of `group`.
fn parse_group(index: &CodeIndex, group: &[Unparsed]) -> Vec<Fresh> {
    let slots: Vec<Mutex<Option<Fresh>>> = group.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        while !index.stop_requested() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(file) = group.get(i) else {
                break;
            };
            let fresh = parse_file(index, file);
            if let Ok(mut slot) = slots[i].lock() {
                *slot = fresh;
            }
        }
    };
    let threads = parse_threads(group.len());
    if threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(work);
            }
        });
    }
    slots.into_iter().filter_map(|slot| slot.into_inner().unwrap_or_default()).collect()
}

/// `None` for a file that cannot be read.
fn parse_file(index: &CodeIndex, file: &Unparsed) -> Option<Fresh> {
    let bytes = std::fs::read(abs(index.root(), &file.path)).ok()?;
    let cache = index.parse_cache.get().map(|c| &**c);
    let text = String::from_utf8_lossy(&bytes);
    let hash = crate::sha::sha256_hex(&bytes);
    let cached = cache.and_then(|c| c.get(&key(EXTRACTOR_VERSION, file.lang, &hash))).is_some();
    let extracted = extract_cached(cache, &hash, file.lang, &text, &index.parses);
    if let Some(c) = cache {
        c.link(&file.blob, &hash);
    }
    Some(Fresh { blob: file.blob.clone(), lang: file.lang, extraction: Extraction(extracted), cached })
}

fn refresh(index: &CodeIndex) -> Result<ViewCounts> {
    let _guard = index.updating.lock().unwrap_or_else(PoisonError::into_inner);
    if index.view() <= 0 && index.root().join(".git").exists() {
        attach(index)?;
    }
    let current = index.view();
    let views: Vec<(i64, String)> = index.read(|c| {
        let mut stmt = c.prepare("SELECT id, root FROM views")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    for (id, root) in views {
        if id != current && !Path::new(&root).is_dir() {
            index.write(move |tx| drop_view(tx, id))?;
        }
    }
    if current <= 0 {
        return Ok(ViewCounts::default());
    }
    let is_git = index.is_git.load(Ordering::Relaxed);
    let Some((branch, head, new_files)) = gitblob::view_snapshot(index.root(), is_git) else {
        return Ok(ViewCounts::default());
    };
    let old_files: HashMap<String, String> = index.read(move |c| {
        let mut stmt = c.prepare("SELECT path, blob FROM view_files WHERE view = ?1")?;
        let rows = stmt
            .query_map([current], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        Ok(rows)
    })?;
    let mut added: Vec<(String, String)> = Vec::new();
    for (path, blob) in &new_files {
        if old_files.get(path) != Some(blob) {
            added.push((path.clone(), blob.clone()));
        }
    }
    let removed: Vec<String> = old_files
        .keys()
        .filter(|path| !new_files.contains_key(*path))
        .cloned()
        .collect();
    let changed = added.len() + removed.len();
    let rows_stamp = stamp(index);
    let stamped = index.read(move |c| sql::meta_get(c, &stamp_key(current)))?;
    let mut parsed = 0usize;
    let mut reused = 0usize;
    let mut threads = 0usize;
    let mut to_store: Vec<(String, Lang, Extraction)> = Vec::new();
    let rebuild = if changed > 0 {
        // One walk applies the ignore rules to every file; asking per file would walk the tree once for each.
        let walked: Vec<StatFile> = walk_stat(index.root(), &index.opts, &index.stop, &AtomicU64::new(0))?
            .into_iter()
            .filter(|f| new_files.contains_key(&f.rel))
            .collect();
        if index.stop_requested() {
            return Ok(ViewCounts::default());
        }
        // Rows written under another extractor or other options are replaced as a whole.
        let same_rules = !old_files.is_empty() && stamped.as_deref() == Some(rows_stamp.as_str());
        let rows: HashMap<String, StoredFile> = if same_rules {
            let rows = index.read(move |c| sql::stored_files(c, current, false))?;
            rows.into_iter().map(|row| (row.path.clone(), row)).collect()
        } else {
            HashMap::new()
        };
        // The rows decide, not git's list: a touch writes rows too, and an ignore rule may be outside git.
        let on_disk: HashSet<&str> = walked.iter().map(|f| f.rel.as_str()).collect();
        let mut gone: Vec<String> = rows.keys().filter(|path| !on_disk.contains(path.as_str())).cloned().collect();
        let blobs_changed: HashSet<&str> = added.iter().map(|(path, _)| path.as_str()).collect();
        let stale: HashSet<String> = walked
            .iter()
            .filter(|f| {
                blobs_changed.contains(f.rel.as_str())
                    || rows
                        .get(&f.rel)
                        .is_none_or(|row| row.dirty || row.mtime != Some(f.mtime) || row.size != Some(f.size))
            })
            .map(|f| f.rel.clone())
            .collect();
        let few = same_rules && stale.len() + gone.len() <= FEW_FILES;
        let walked: Vec<StatFile> =
            if few { walked.into_iter().filter(|f| stale.contains(&f.rel)).collect() } else { walked };
        let admitted: Vec<String> = walked.iter().map(|f| f.rel.clone()).collect();
        let mut first_path: HashMap<String, String> = HashMap::new();
        for path in &admitted {
            if let Some(blob) = new_files.get(path) {
                first_path.entry(blob.clone()).or_insert_with(|| path.clone());
            }
        }
        let mut extractions: HashMap<String, Extraction> = HashMap::new();
        let mut unparsed: Vec<Unparsed> = Vec::new();
        for (blob, path) in &first_path {
            if let Some(stored) = facts::stored(index, blob)? {
                extractions.insert(blob.clone(), stored);
                reused += 1;
                continue;
            }
            let Some(lang) = index.opts.lang_of(path) else {
                continue;
            };
            let cache = index.parse_cache.get().map(|c| &**c);
            if let Some(hash) = cache.and_then(|c| c.lookup(blob))
                && let Some(ext) = cache.and_then(|c| c.get(&key(EXTRACTOR_VERSION, lang, &hash)))
            {
                extractions.insert(blob.clone(), ext.clone());
                to_store.push((blob.clone(), lang, ext));
                reused += 1;
                continue;
            }
            unparsed.push(Unparsed { blob: blob.clone(), lang, path: path.clone() });
        }
        threads = parse_threads(unparsed.len());
        for group in unparsed.chunks(GROUP_FILES) {
            if index.stop_requested() {
                break;
            }
            let fresh = parse_group(index, group);
            let saved = index.write(move |tx| {
                let at = now_ms();
                for f in &fresh {
                    facts::put(tx, &f.blob, f.lang, &f.extraction, at)?;
                }
                Ok(fresh)
            })?;
            for f in saved {
                if f.cached {
                    reused += 1;
                } else {
                    parsed += 1;
                }
                extractions.insert(f.blob, f.extraction);
            }
        }
        // The view keeps its old rows; the facts written so far serve the next refresh.
        if index.stop_requested() {
            return Ok(ViewCounts::default());
        }
        let mut snap: Vec<FileSnap> = Vec::new();
        let mut rejected: Vec<incr::Rejected> = Vec::new();
        for file in &walked {
            let path = &file.rel;
            let Some(blob) = new_files.get(path) else {
                continue;
            };
            let Some(ext) = extractions.get(blob) else {
                continue;
            };
            // Stamped as the incremental path does; a file rejected for its content gets a row.
            match read_if_accepted(&abs(index.root(), path), file.rel.clone(), file.lang) {
                Ok(Some(read)) => snap.push(FileSnap {
                    path: path.clone(),
                    lang: file.lang,
                    hash: Some(read.hash),
                    lines: i64::from(read.lines),
                    error: ext.0.error.clone(),
                    facts: ext.0.facts.clone(),
                    mtime: Some(file.mtime),
                    size: Some(file.size),
                    dirty: 0,
                }),
                Ok(None) => rejected.push(incr::Rejected {
                    rel: file.rel.clone(),
                    mtime: file.mtime,
                    size: file.size,
                }),
                Err(_) => {}
            }
        }
        if few {
            let parsed: Vec<incr::Parsed> = snap
                .into_iter()
                .map(|f| incr::Parsed {
                    blob: new_files.get(&f.path).cloned(),
                    rel: f.path,
                    lang: f.lang,
                    hash: f.hash.unwrap_or_default(),
                    lines: f.lines,
                    mtime: f.mtime.unwrap_or_default(),
                    size: f.size.unwrap_or_default(),
                    error: f.error,
                    facts: f.facts,
                })
                .collect();
            let kept: HashSet<&str> = parsed.iter().map(|p| p.rel.as_str()).collect();
            gone.extend(stale.iter().filter(|p| rows.contains_key(*p) && !kept.contains(p.as_str())).cloned());
            Some(Rows::Few(gone, parsed, rejected))
        } else {
            let mentioned: Vec<(String, BTreeSet<String>)> = snap
                .iter()
                .map(|f| (f.path.clone(), incr::mentions(&f.facts)))
                .collect();
            let tag_rows: Vec<(String, Vec<(u32, String)>)> =
                snap.iter().map(|f| (f.path.clone(), f.facts.tags.clone())).collect();
            let (files, edges, rehashed) = full::materialize(snap, false);
            Some(Rows::All(files, edges, mentioned, tag_rows, rehashed, rejected))
        }
    } else {
        None
    };
    let at = now_ms();
    index.write(move |tx| {
        tx.execute_batch("PRAGMA cache_size = -65536")?;
        tx.execute(
            "UPDATE views SET branch = ?2, head = ?3, at = ?4 WHERE id = ?1",
            params![current, branch, head, at],
        )?;
        for (path, blob) in &added {
            tx.prepare_cached(
                "INSERT INTO view_files (view, path, blob) VALUES (?1, ?2, ?3)
                 ON CONFLICT(view, path) DO UPDATE SET blob = excluded.blob",
            )?
            .execute(params![current, path, blob])?;
        }
        for path in &removed {
            tx.execute("DELETE FROM view_files WHERE view = ?1 AND path = ?2", params![current, path])?;
        }
        for (blob, lang, ext) in &to_store {
            facts::put(tx, blob, *lang, ext, at)?;
        }
        if parsed > 0 {
            sql::meta_set(tx, "parse_threads", &threads.to_string())?;
        }
        match rebuild {
            Some(Rows::All(files, edges, mentioned, tag_rows, rehashed, rejected)) => {
                sql::replace_view(tx, current, &files, &edges)?;
                for r in &rejected {
                    sql::upsert_file(
                        tx,
                        current,
                        &WriteFile {
                            path: r.rel.clone(),
                            lang: None,
                            hash: None,
                            lines: None,
                            refs: None,
                            error: None,
                            mtime: Some(r.mtime),
                            size: Some(r.size),
                            dirty: 0,
                            symbols: Vec::new(),
                        },
                        at,
                    )?;
                }
                sql::meta_set(tx, &stamp_key(current), &rows_stamp)?;
                // A collision found here sends the next small change through the full recompute.
                if rehashed > 0 {
                    sql::meta_set(tx, "collisions", &rehashed.to_string())?;
                }
                for (path, names) in &mentioned {
                    incr::save_mentions(tx, current, path, names)?;
                }
                for (path, tags) in &tag_rows {
                    super::tags::replace(tx, current, path, tags)?;
                }
            }
            Some(Rows::Few(gone, parsed, rejected)) => {
                // A fill that is under way keeps its state and its progress.
                let was = |key: &str| sql::meta_get(tx, key);
                let (state, reason, done, total) = (was("state")?, was("reason")?, was("done")?, was("total")?);
                incr::apply_batch(tx, current, &gone, &parsed, &rejected, (parsed.len(), parsed.len()))?;
                sql::set_state(tx, state.as_deref().unwrap_or("ready"), reason.as_deref().unwrap_or(""))?;
                for (key, value) in [("done", done), ("total", total)] {
                    if let Some(value) = value {
                        sql::meta_set(tx, key, &value)?;
                    }
                }
            }
            None => {}
        }
        let cutoff = at - 30 * 86_400_000;
        tx.execute(
            "DELETE FROM facts WHERE (blob, version) IN (
               SELECT f.blob, f.version FROM facts f
               WHERE f.at < ?1
                 AND NOT EXISTS (SELECT 1 FROM view_files vf WHERE vf.blob = f.blob)
                 AND NOT EXISTS (SELECT 1 FROM h_files hf WHERE hf.new_blob = f.blob OR hf.old_blob = f.blob)
               LIMIT 2000)",
            [cutoff],
        )?;
        Ok(())
    })?;
    Ok(ViewCounts { parsed, reused, replaced: changed })
}

/// Told after a checkout or a merge; `true` when the view's head or branch had changed.
pub fn head_moved(index: &CodeIndex) -> Result<bool> {
    let view = index.view();
    if view <= 0 {
        return Ok(false);
    }
    let stored: Option<(String, String)> = index.read(move |c| {
        Ok(c.query_row("SELECT branch, head FROM views WHERE id = ?1", [view], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?)
    })?;
    let Some((branch, head)) = stored else {
        return Ok(false);
    };
    let is_git = index.is_git.load(Ordering::Relaxed);
    let Some((now_branch, now_head, _)) = gitblob::view_snapshot(index.root(), is_git) else {
        return Ok(false);
    };
    Ok(now_branch != branch || now_head != head)
}
