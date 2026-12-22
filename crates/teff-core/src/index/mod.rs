//! Symbol index and call graph, stored in the project's `teff.db`.

mod edge;
mod error;
mod extract;
mod full;
mod guard;
mod ids;
mod incr;
mod lang;
mod map;
mod rank;
mod resolve;
mod sql;
mod walk;

pub mod candidates;
pub mod facts;
pub mod gitblob;
pub mod parse_cache;
pub mod tags;
pub mod touch;
pub mod view;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub use edge::{Edge, EdgeKind, EdgeOrigin, edges_in};
pub use error::{IndexError, Result};
pub use extract::body_hash;
pub use facts::facts_of;
pub use guard::{Verdict, check_cheap, check_count, check_root};
pub use ids::{shown, strip};
pub use lang::{Lang, SymbolKind};
pub use walk::{DEFAULT_EXCLUDES, IndexOptions, is_excluded, walker};

use walk::{abs, normalize_rel, path_included};

/// True while the engine runs a turn; the idle fill of an index built on first touch waits while it is set.
#[derive(Debug, Default)]
pub struct IndexGate {
    busy: AtomicBool,
}

impl IndexGate {
    /// Set by the engine at the start of a turn and cleared at its end.
    pub fn set_busy(&self, on: bool) {
        self.busy.store(on, Ordering::Relaxed);
    }

    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SymbolId(pub String);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Symbol {
    pub id: SymbolId,
    pub file: String,
    pub lang: Lang,
    pub name: String,
    pub qualified: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub start_line: u32,
    pub end_line: u32,
    pub exported: bool,
    pub rank: f64,
}

pub struct IndexReport {
    pub files_seen: usize,
    pub files_indexed: usize,
    pub files_removed: usize,
    pub files_failed: usize,
    pub symbols: usize,
    pub edges: usize,
    pub ms: u64,
}

pub struct MapRender {
    pub text: String,
    pub shown: usize,
    pub total: usize,
    pub tokens: usize,
}

pub struct CodeIndex {
    db: Arc<teff_store::Db>,
    root: PathBuf,
    /// Set by the session at its end; a build stops at the next file boundary.
    stop: AtomicBool,
    /// Wakes a thread that waits in [`CodeIndex::wait_stop`].
    stop_wake: (Mutex<()>, Condvar),
    /// Rows written by this handle since it opened (files, symbols, edges, mentions).
    writes: AtomicU64,
    /// The `[index]` exclude globs and languages the walk honours.
    opts: IndexOptions,
    /// Files read and parsed by this handle.
    reads: AtomicU64,
    /// Files this handle asked the file system about.
    stats: AtomicU64,
    /// PageRank runs this handle started.
    rank_runs: AtomicU64,
    /// Set when the guard refuses the folder after the handle was opened; nothing is marked or read.
    off: AtomicBool,
    /// Files this handle passed to the extractor.
    parses: AtomicU64,
    /// Symbol ids print with a `sym:` prefix (`index.typed_ids`).
    typed_ids: AtomicBool,
    /// The shared parse cache, attached once.
    parse_cache: OnceLock<Arc<parse_cache::ParseCache>>,
    /// The memory store that takes the `errors` rows; the code file has no such table.
    error_log: OnceLock<Arc<teff_store::Db>>,
    /// The idle signal the engine sets around each turn.
    gate: IndexGate,
    /// Git blob maps this handle's builds asked for.
    blob_maps: AtomicU64,
    /// Whether the folder is a git repository; without one no git command runs.
    is_git: AtomicBool,
    /// Held for the whole of one update, so two never reconcile at the same time.
    updating: Mutex<()>,
    /// The `views` row this session reads; 0 until a view is opened.
    view: AtomicI64,
    /// The project store, where memories and reasons live.
    memory: OnceLock<Arc<teff_store::Db>>,
}

/// The database of the code index, and whether it had to be made again.
pub struct CodeStore {
    pub db: Arc<teff_store::Db>,
    pub rebuilt: bool,
}

// [SOT:store:code-rebuild] A missing or damaged code file is made again; a damaged file is set aside first.
/// Opens the code store of `paths`.
pub fn open_code(paths: &teff_store::StorePaths) -> teff_store::Result<CodeStore> {
    let path = paths.code_db();
    let empty = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 0);
    if !empty {
        match teff_store::Db::open_as(&path, teff_store::StoreKind::Code) {
            Ok(db) => return Ok(CodeStore { db: Arc::new(db), rebuilt: false }),
            Err(teff_store::StoreError::Invalid(_)) => {}
            Err(teff_store::StoreError::Sqlite(e))
                if matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)) => {}
            // Busy, locked or unopenable: the file may be live, so it stays where it is.
            Err(e) => return Err(e),
        }
    }
    set_aside(&path)?;
    let db = Arc::new(teff_store::Db::open_as(&path, teff_store::StoreKind::Code)?);
    Ok(CodeStore { db, rebuilt: true })
}

/// Renames an empty, damaged or foreign code file to `code.teffdb.bad-<unix seconds>`.
fn set_aside(path: &Path) -> teff_store::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".bad-{}", teff_store::now_ms() / 1000));
    std::fs::rename(path, PathBuf::from(name)).map_err(|e| teff_store::StoreError::Io {
        op: "set aside",
        path: path.to_path_buf(),
        source: e,
    })?;
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        let _ = std::fs::remove_file(side);
    }
    Ok(())
}

impl CodeIndex {
    // [SOT:store:code-db] The index opens the code file and never the session's memory file.
    /// Opens against a migrated project database; an older index layout is brought up in place and rebuilt once.
    pub fn open(db: Arc<teff_store::Db>, root: PathBuf) -> Result<Self> {
        Self::open_with(db, root, IndexOptions::default())
    }

    /// [`CodeIndex::open`] with the `[index]` exclude globs and language list.
    pub fn open_with(db: Arc<teff_store::Db>, root: PathBuf, opts: IndexOptions) -> Result<Self> {
        if !db.read(sql::schema_ok)? {
            db.write(sql::migrate)?;
        }
        let index = Self {
            db,
            root,
            stop: AtomicBool::new(false),
            stop_wake: (Mutex::new(()), Condvar::new()),
            writes: AtomicU64::new(0),
            opts,
            reads: AtomicU64::new(0),
            stats: AtomicU64::new(0),
            rank_runs: AtomicU64::new(0),
            off: AtomicBool::new(false),
            parses: AtomicU64::new(0),
            typed_ids: AtomicBool::new(false),
            parse_cache: OnceLock::new(),
            error_log: OnceLock::new(),
            gate: IndexGate::default(),
            blob_maps: AtomicU64::new(0),
            is_git: AtomicBool::new(true),
            updating: Mutex::new(()),
            view: AtomicI64::new(0),
            memory: OnceLock::new(),
        };
        if index.root.join(".git").exists() {
            view::attach(&index)?;
        }
        Ok(index)
    }

    /// The code store this index reads and writes.
    pub fn db(&self) -> &teff_store::Db {
        &self.db
    }

    /// The view every read filters by.
    pub fn view(&self) -> i64 {
        self.view.load(Ordering::Relaxed)
    }

    /// Set by the reconcile of a view.
    #[doc(hidden)]
    pub fn set_view(&self, view: i64) {
        self.view.store(view, Ordering::Relaxed);
    }

    /// Attaches the project store once; a second call is ignored.
    pub fn attach_memory(&self, memory: Arc<teff_store::Db>) {
        let _ = self.memory.set(memory);
    }

    pub fn memory(&self) -> Option<&teff_store::Db> {
        self.memory.get().map(|m| &**m)
    }

    /// Turns the handle into a no-op: the guard refused this folder.
    pub fn disable(&self) {
        self.off.store(true, Ordering::Relaxed);
    }

    // Index failures are recorded in the memory store, never in the code file.
    pub fn set_error_log(&self, db: Arc<teff_store::Db>) {
        let _ = self.error_log.set(db);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Asks a running or future build to end at the next file boundary, committing what it has.
    pub fn request_stop(&self) {
        let held = self.stop_wake.0.lock().unwrap_or_else(PoisonError::into_inner);
        self.stop.store(true, Ordering::Relaxed);
        drop(held);
        self.stop_wake.1.notify_all();
    }

    /// Waits up to `limit` for a stop request; true when one was made.
    pub fn wait_stop(&self, limit: Duration) -> bool {
        let held = self.stop_wake.0.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.stop_wake.1.wait_timeout_while(held, limit, |()| !self.stop_requested()));
        self.stop_requested()
    }

    /// Lets builds run again after [`CodeIndex::request_stop`].
    pub fn clear_stop(&self) {
        self.stop.store(false, Ordering::Relaxed);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Rows this handle has written so far: file rows, symbols, edges and name mentions.
    pub fn rows_written(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }

    /// Files this handle has read and parsed so far (test hook).
    #[doc(hidden)]
    pub fn files_read(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    /// Files this handle has asked the file system about so far (test hook).
    #[doc(hidden)]
    pub fn files_stat(&self) -> u64 {
        self.stats.load(Ordering::Relaxed)
    }

    /// Files this handle has passed to the extractor so far (test hook).
    #[doc(hidden)]
    pub fn files_parsed(&self) -> u64 {
        self.parses.load(Ordering::Relaxed)
    }

    /// Prints symbol ids with the `sym:` prefix from now on (`index.typed_ids`).
    pub fn set_typed_ids(&self, on: bool) {
        self.typed_ids.store(on, Ordering::Relaxed);
    }

    pub fn typed_ids(&self) -> bool {
        self.typed_ids.load(Ordering::Relaxed)
    }

    /// Says whether the folder is a git repository (the default); builds ask git only then.
    pub fn set_is_git(&self, on: bool) {
        self.is_git.store(on, Ordering::Relaxed);
    }

    /// Attaches the shared parse cache once; a second call is ignored.
    pub fn set_parse_cache(&self, cache: Arc<parse_cache::ParseCache>) {
        let _ = self.parse_cache.set(cache);
    }

    /// The idle signal: set by the engine around each turn.
    pub fn gate(&self) -> &IndexGate {
        &self.gate
    }

    /// Git blob maps this handle's builds have asked for so far (test hook).
    #[doc(hidden)]
    pub fn blob_maps_built(&self) -> u64 {
        self.blob_maps.load(Ordering::Relaxed)
    }

    /// PageRank runs this handle has started (test hook).
    #[doc(hidden)]
    pub fn rank_runs(&self) -> u64 {
        self.rank_runs.load(Ordering::Relaxed)
    }

    /// How many files the index holds now (the ones with a language and symbols read).
    pub fn indexed_files(&self) -> Result<usize> {
        let view = self.view();
        self.read(move |c| {
            let n: i64 = c.query_row(
                "SELECT count(*) FROM index_files WHERE view = ?1 AND lang IS NOT NULL",
                [view],
                |r| r.get(0),
            )?;
            Ok(n as usize)
        })
    }

    fn read<T>(&self, f: impl FnOnce(&rusqlite::Connection) -> teff_store::Result<T>) -> Result<T> {
        Ok(self.db.read(f)?)
    }

    fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction) -> teff_store::Result<T> + Send + 'static,
    ) -> Result<T> {
        Ok(self.db.write(f)?)
    }

    // PageRank runs here, on the first read after the graph changed and no build is writing.
    fn read_ranked<T>(
        &self,
        f: impl Fn(&rusqlite::Connection) -> teff_store::Result<T>,
    ) -> Result<T> {
        let stale = self.read(|c| Ok(sql::rank_dirty(c)? && !sql::is_building(c)?))?;
        if stale {
            self.rank_runs.fetch_add(1, Ordering::Relaxed);
            let view = self.view();
            self.write(move |tx| sql::recompute_ranks(tx, view))?;
        }
        self.read(f)
    }

    /// Replaces the whole index with a fresh read of the tree.
    pub fn rebuild(&self) -> Result<IndexReport> {
        if self.view() > 0 {
            let t0 = Instant::now();
            view::reconcile(self)?;
            return self.report(t0, 0);
        }
        if self.off.load(Ordering::Relaxed) {
            return self.update(incr::Scope::Tree);
        }
        let view = self.view();
        self.write(move |tx| sql::clear_all(tx, view))?;
        self.update(incr::Scope::Tree)
    }

    pub fn mark_dirty(&self, path: &str) -> Result<()> {
        if self.off.load(Ordering::Relaxed) {
            return Ok(());
        }
        let rel = normalize_rel(path);
        let view = self.view();
        self.write(move |tx| sql::mark_dirty_path(tx, view, &rel))?;
        Ok(())
    }

    /// Re-reads the files marked dirty (a turn end); edits made outside the session wait for [`CodeIndex::ensure`].
    pub fn reconcile(&self) -> Result<IndexReport> {
        if self.view() > 0 {
            let t0 = Instant::now();
            view::reconcile(self)?;
            return self.report(t0, 0);
        }
        self.update(incr::Scope::Marked)
    }

    fn update(&self, scope: incr::Scope) -> Result<IndexReport> {
        let _updating = self.updating.lock().unwrap_or_else(PoisonError::into_inner);
        let t0 = Instant::now();
        if self.off.load(Ordering::Relaxed) {
            return Ok(IndexReport { files_seen: 0, files_indexed: 0, files_removed: 0, files_failed: 0, symbols: 0, edges: 0, ms: 0 });
        }
        let run = incr::Run {
            db: &self.db,
            root: &self.root,
            opts: &self.opts,
            stop: &self.stop,
            writes: &self.writes,
            reads: &self.reads,
            stats: &self.stats,
            parses: &self.parses,
            blob_maps: &self.blob_maps,
            cache: self.parse_cache.get().map(|c| &**c),
            is_git: self.is_git.load(Ordering::Relaxed),
            error_log: self.error_log.get().map(|db| &**db),
            view: self.view(),
        };
        let outcome = incr::reconcile(&run, scope)?;
        self.report(t0, outcome.removed)
    }

    fn report(&self, t0: Instant, files_removed: usize) -> Result<IndexReport> {
        let view = self.view();
        let (files_seen, files_failed, symbols, edges) = self.read(move |c| {
            let count = |sql: &str| c.query_row(sql, [view], |r| r.get::<_, i64>(0));
            Ok((
                count("SELECT count(*) FROM index_files WHERE view = ?1 AND lang IS NOT NULL")? as usize,
                count("SELECT count(*) FROM index_files WHERE view = ?1 AND lang IS NOT NULL AND error IS NOT NULL")?
                    as usize,
                count("SELECT count(*) FROM symbols WHERE view = ?1")? as usize,
                count("SELECT count(*) FROM edges WHERE view = ?1")? as usize,
            ))
        })?;
        Ok(IndexReport {
            files_seen,
            files_indexed: files_seen - files_failed,
            files_removed,
            files_failed,
            symbols,
            edges,
            ms: t0.elapsed().as_millis() as u64,
        })
    }

    /// Walks the whole tree: files added, removed or changed (time, size) or marked dirty are re-read.
    pub fn ensure(&self) -> Result<IndexReport> {
        if self.view() > 0 {
            let t0 = Instant::now();
            view::reconcile(self)?;
            return self.report(t0, 0);
        }
        self.update(incr::Scope::Tree)
    }

    pub fn is_indexed(&self, path: &str) -> Result<bool> {
        let rel = normalize_rel(path);
        if !path_included(&self.root, &rel, &self.opts) {
            return Ok(false);
        }
        let view = self.view();
        self.read(move |c| sql::is_indexed_row(c, view, &rel))
    }

    pub fn included(&self, path: &str) -> bool {
        !self.off.load(Ordering::Relaxed) && path_included(&self.root, path, &self.opts)
    }

    pub fn symbol(&self, id: &SymbolId) -> Result<Option<Symbol>> {
        let id = id.0.clone();
        let view = self.view();
        self.read_ranked(move |c| {
            let suffix = format!("WHERE s.view = {view} AND s.id = ?1");
            sql::symbols_with_lang(c, &suffix, Some(&id)).map(|mut v| v.pop())
        })
    }

    pub fn source(&self, id: &SymbolId) -> Result<Option<String>> {
        let Some(sym) = self.symbol(id)? else {
            return Ok(None);
        };
        let path = abs(&self.root, &sym.file);
        let text = std::fs::read_to_string(&path).map_err(error::io("read", &path))?;
        let lines: Vec<&str> = text.lines().collect();
        let start = (sym.start_line as usize).saturating_sub(1);
        let end = (sym.end_line as usize).min(lines.len());
        if start >= lines.len() || start >= end {
            return Ok(Some(String::new()));
        }
        Ok(Some(lines[start..end].join("\n")))
    }

    pub fn file_symbols(&self, path: &str) -> Result<Vec<Symbol>> {
        let rel = normalize_rel(path);
        let view = self.view();
        self.read_ranked(move |c| {
            let suffix = format!("WHERE s.view = {view} AND s.file = ?1 ORDER BY s.start_line, s.id");
            sql::symbols_with_lang(c, &suffix, Some(&rel))
        })
    }

    pub fn symbol_at(&self, path: &str, line: u32) -> Result<Option<Symbol>> {
        let mut syms = self.file_symbols(path)?;
        syms.retain(|s| s.start_line <= line && line <= s.end_line);
        syms.sort_by_key(|s| (s.end_line - s.start_line, s.id.0.clone()));
        Ok(syms.into_iter().next())
    }

    pub fn overlapping(&self, path: &str, start: u32, end: u32) -> Result<Vec<Symbol>> {
        let mut syms = self.file_symbols(path)?;
        syms.retain(|s| s.start_line <= end && s.end_line >= start);
        Ok(syms)
    }

    /// Symbols matching `query`: exact name, qualified suffix, name prefix, signature; by rank then id, top `limit`.
    pub fn find(&self, query: &str, limit: usize) -> Result<Vec<Symbol>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let q = query.to_ascii_lowercase();
        let view = self.view();
        self.read_ranked(|c| {
            let mut out: Vec<Symbol> = Vec::new();
            let mut seen = HashSet::new();
            for tier in 1..=4u8 {
                if out.len() >= limit {
                    break;
                }
                for s in sql::find_tier(c, view, tier, &q, query, limit)? {
                    if seen.insert(s.id.0.clone()) {
                        out.push(s);
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
            }
            Ok(out)
        })
    }

    /// The query plan of every `find` tier, one line per plan step.
    pub fn explain_find(&self, query: &str, limit: usize) -> Result<Vec<String>> {
        let q = query.to_ascii_lowercase();
        let view = self.view();
        self.read(move |c| sql::find_plans(c, view, &q, query, limit))
    }

    /// `find` as it was before the SQL tiers (every symbol in memory); the tests compare `find` to it.
    #[doc(hidden)]
    pub fn find_reference(&self, query: &str, limit: usize) -> Result<Vec<Symbol>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let q = query.to_ascii_lowercase();
        let view = self.view();
        let all = self.read_ranked(move |c| sql::find_rows(c, view))?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push_tier =
            |pred: &dyn Fn(&Symbol) -> bool, bag: &mut Vec<Symbol>, exact_case_first: bool| {
                let mut tier: Vec<Symbol> = all
                    .iter()
                    .filter(|s| pred(s) && !seen.contains(&s.id.0))
                    .cloned()
                    .collect();
                tier.sort_by(|a, b| {
                    let case = if exact_case_first {
                        (b.name == query).cmp(&(a.name == query))
                    } else {
                        std::cmp::Ordering::Equal
                    };
                    case.then(
                        b.rank
                            .partial_cmp(&a.rank)
                            .unwrap_or(std::cmp::Ordering::Equal),
                    )
                    .then(a.id.0.cmp(&b.id.0))
                });
                for s in tier {
                    seen.insert(s.id.0.clone());
                    bag.push(s);
                    if bag.len() >= limit {
                        break;
                    }
                }
            };
        push_tier(&|s| s.name.eq_ignore_ascii_case(&q), &mut out, true);
        if out.len() < limit {
            push_tier(
                &|s| {
                    let ql = s.qualified.to_ascii_lowercase();
                    ql == q || ql.ends_with(&format!("::{q}")) || ql.ends_with(&format!(".{q}"))
                },
                &mut out,
                false,
            );
        }
        if out.len() < limit {
            push_tier(
                &|s| s.name.to_ascii_lowercase().starts_with(&q),
                &mut out,
                false,
            );
        }
        if out.len() < limit {
            push_tier(
                &|s| s.signature.to_ascii_lowercase().contains(&q),
                &mut out,
                false,
            );
        }
        Ok(out)
    }

    pub fn resolve_name(&self, name: &str) -> Result<Vec<Symbol>> {
        let name = name.to_string();
        let rev = sql::qual_rev(&name);
        let view = self.view();
        self.read_ranked(move |c| {
            let suffix = format!(
                "WHERE s.view = {view} AND (s.name = ?1 OR (s.qual_rev = ?2 AND s.qualified = ?1))
                 ORDER BY s.file, s.start_line, s.id"
            );
            sql::symbols_where(
                c,
                &suffix,
                vec![
                    rusqlite::types::Value::Text(name.clone()),
                    rusqlite::types::Value::Text(rev.clone()),
                ],
            )
        })
    }

    pub fn callers(&self, id: &SymbolId) -> Result<Vec<Symbol>> {
        let id = id.0.clone();
        let view = self.view();
        self.read_ranked(move |c| {
            let suffix = format!(
                "JOIN edges e ON e.view = s.view AND e.caller = s.id
                 WHERE s.view = {view} AND e.rel = 'calls' AND e.callee = ?1 ORDER BY s.file, s.start_line, s.id"
            );
            sql::symbols_with_lang(c, &suffix, Some(&id))
        })
    }

    pub fn callees(&self, id: &SymbolId) -> Result<Vec<Symbol>> {
        let id = id.0.clone();
        let view = self.view();
        self.read_ranked(move |c| {
            let suffix = format!(
                "JOIN edges e ON e.view = s.view AND e.callee = s.id
                 WHERE s.view = {view} AND e.rel = 'calls' AND e.caller = ?1 ORDER BY s.file, s.start_line, s.id"
            );
            sql::symbols_with_lang(c, &suffix, Some(&id))
        })
    }

    pub fn caller_count(&self, id: &SymbolId) -> Result<usize> {
        let id = id.0.clone();
        let view = self.view();
        self.read(move |c| sql::caller_count_of(c, view, &id))
    }

    pub fn top_symbols(&self, path: &str, n: usize) -> Result<Vec<Symbol>> {
        let mut v = self.file_symbols(path)?;
        v.sort_by(|a, b| {
            b.rank
                .partial_cmp(&a.rank)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.id.0.cmp(&b.id.0))
        });
        v.truncate(n);
        Ok(v)
    }

    pub fn map(&self, scope: Option<&str>, budget_tokens: usize) -> Result<MapRender> {
        // Every shown symbol costs at least one token, so no more than the budget can be shown.
        let take = budget_tokens.saturating_add(1);
        let scope = scope.map(str::to_string);
        let view = self.view();
        let (top, total) = self.read_ranked(|c| sql::ranked_in_scope(c, view, scope.as_deref(), take))?;
        Ok(map::render(&top, total, budget_tokens, self.typed_ids()))
    }

    pub fn dump(&self) -> Result<String> {
        let view = self.view();
        self.read_ranked(move |c| sql::dump_tables(c, view))
    }

    /// The dump of the full algorithm over the tree on disk; the incremental engine must match it.
    #[doc(hidden)]
    pub fn reference_dump(&self) -> Result<String> {
        let is_git = self.is_git.load(Ordering::Relaxed);
        full::reference_dump(&self.root, &self.opts, self.parse_cache.get().map(|c| &**c), is_git)
    }
}

/// One definition read from source text (not from the index).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub start_line: u32,
    pub exported: bool,
}

/// The definitions the index would store for `source` at `path`; none for an unknown language or a file that does not parse.
pub fn symbols_in_source(source: &str, path: &str) -> Vec<SourceSymbol> {
    let Some(lang) = Lang::from_path(path) else {
        return Vec::new();
    };
    extract::extract(source, lang)
        .facts
        .symbols
        .into_iter()
        .map(|s| SourceSymbol { name: s.name, kind: s.kind, start_line: s.start_line, exported: s.exported })
        .collect()
}

/// The one line `/context` shows for the index: state, files, symbols, last build.
pub fn status_line(db: &teff_store::Db) -> String {
    db.read(sql::status_line)
        .unwrap_or_else(|_| "index: not built".into())
}

/// Records on the project database why no index is built here (`off` or `skipped`).
pub fn record_state(db: &teff_store::Db, state: &'static str, reason: String) {
    db.submit(move |tx| sql::set_state(tx, state, &reason));
}
