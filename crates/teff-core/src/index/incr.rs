//! [SOT:index:reconcile] Parse only changed files on a worker pool and rewrite only their rows and edges.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use teff_store::{Db, now_ms};

use super::edge::{Edge, EdgeKind, EdgeOrigin};
use super::extract::{Extracted, FileFacts, RawCall, RawImport, StoredRefs};
use super::full::{apply_full, natural_identity, unique};
use super::gitblob::Blobs;
use super::ids::{IdRow, assign};
use super::lang::{Lang, SymbolKind};
use super::parse_cache::{Extraction, ParseCache, extract_cached};
use super::resolve::{self, FileView, IndexedSym, Universe, last_ident};
use super::sql::{self, StoredFile, WriteFile};
use super::walk::{IndexOptions, StatFile, read_walked, stat_one, walk_stat};
use super::{Symbol, SymbolId};

/// Files parsed and written per transaction.
const BATCH_FILES: usize = 256;

pub(crate) struct Run<'a> {
    pub db: &'a Arc<Db>,
    /// Where a file's parse error is logged; without one it stays on the file row only.
    pub error_log: Option<&'a Db>,
    pub root: &'a Path,
    pub opts: &'a IndexOptions,
    pub stop: &'a AtomicBool,
    pub writes: &'a AtomicU64,
    /// Files read and parsed by this handle.
    pub reads: &'a AtomicU64,
    /// Files this handle asked the file system about.
    pub stats: &'a AtomicU64,
    /// Files this handle passed to the extractor.
    pub parses: &'a AtomicU64,
    /// Git blob maps this handle's builds asked for.
    pub blob_maps: &'a AtomicU64,
    /// The shared parse cache, when one is attached.
    pub cache: Option<&'a ParseCache>,
    /// Whether the folder is a git repository.
    pub is_git: bool,
    /// The view whose rows this build reads and writes.
    pub view: i64,
}

/// What a reconcile looks at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Walk and stat the whole tree: finds edits made outside this session.
    Tree,
    /// Only the paths marked dirty, as a turn end does: they were edited here, so git is not asked.
    Marked,
    /// The marked paths a touch or the idle fill asks for; one never read may take its hash from git.
    Asked,
}

pub(crate) struct Outcome {
    pub removed: usize,
}

/// A file read and parsed, ready to be written.
#[derive(Clone)]
pub(crate) struct Parsed {
    pub rel: String,
    pub lang: Lang,
    pub hash: String,
    pub blob: Option<String>,
    pub lines: i64,
    pub mtime: i64,
    pub size: i64,
    pub error: Option<String>,
    pub facts: FileFacts,
}

/// A file read but not admitted (not UTF-8, minified), kept as a row so it is not read again while unchanged.
pub(crate) struct Rejected {
    pub rel: String,
    pub mtime: i64,
    pub size: i64,
}

enum Item {
    Parsed(Box<Parsed>),
    Rejected(Rejected),
}

/// Two seconds in nanoseconds: a file stamped this close to its index time may have changed unseen (git's racy-clean rule).
const RACY_NS: i64 = 2_000_000_000;

fn racy(indexed_at: Option<i64>, mtime: i64) -> bool {
    indexed_at.is_none_or(|at| (at.saturating_mul(1_000_000) - mtime).abs() < RACY_NS)
}

/// Brings the index up to date; a set stop flag ends it at the next file boundary with finished files committed.
pub(crate) fn reconcile(run: &Run<'_>, scope: Scope) -> super::Result<Outcome> {
    let (walked, stored, mut removed) = match scope {
        Scope::Tree => {
            let walked = walk_stat(run.root, run.opts, run.stop, run.stats)?;
            if run.stop.load(Ordering::Relaxed) {
                return Ok(Outcome { removed: 0 });
            }
            let stored = run.db.read(|c| sql::stored_files(c, run.view, false))?;
            let on_disk: HashSet<&str> = walked.iter().map(|w| w.rel.as_str()).collect();
            let gone = stored.iter().filter(|s| !on_disk.contains(s.path.as_str())).map(|s| s.path.clone()).collect();
            (walked, stored, gone)
        }
        Scope::Marked | Scope::Asked => {
            let stored = run.db.read(|c| sql::stored_files(c, run.view, true))?;
            let mut walked = Vec::new();
            let mut gone = Vec::new();
            for s in &stored {
                match stat_one(run.root, &s.path, run.opts, run.stats) {
                    Some(f) => walked.push(f),
                    None => gone.push(s.path.clone()),
                }
            }
            (walked, stored, gone)
        }
    };
    let by_path: HashMap<&str, &StoredFile> = stored.iter().map(|s| (s.path.as_str(), s)).collect();
    let todo: Vec<&StatFile> = walked
        .iter()
        .filter(|w| match by_path.get(w.rel.as_str()) {
            None => true,
            Some(s) => s.dirty || s.mtime != Some(w.mtime) || s.size != Some(w.size) || racy(s.indexed_at, w.mtime),
        })
        .collect();
    // Only a file with no row, or a clean row of another time or size, may take its hash from git.
    let unfilled: Vec<&StatFile> = todo
        .iter()
        .copied()
        .filter(|w| {
            by_path.get(w.rel.as_str()).is_none_or(|s| {
                if s.dirty {
                    scope == Scope::Asked && s.mtime.is_none()
                } else {
                    s.mtime != Some(w.mtime) || s.size != Some(w.size)
                }
            })
        })
        .collect();
    let blobs = run.cache.filter(|_| !unfilled.is_empty()).map(|cache| {
        if run.is_git {
            run.blob_maps.fetch_add(1, Ordering::Relaxed);
        }
        Blobs::load(run.root, run.opts, cache, run.is_git, unfilled.iter().copied())
    });
    let total = todo.len();
    let mut outcome = Outcome { removed: 0 };
    let mut done = 0usize;
    let mut stopped = false;
    let worked = total > 0 || !removed.is_empty();
    let mut batches: Vec<&[&StatFile]> = todo.chunks(BATCH_FILES).collect();
    if batches.is_empty() && !removed.is_empty() {
        batches.push(&[]);
    }
    for chunk in batches {
        if run.stop.load(Ordering::Relaxed) {
            stopped = true;
            break;
        }
        let items = parse_batch(run.root, chunk, run.stop, run.reads, run.parses, run.cache, blobs.as_ref());
        let mut parsed: Vec<Parsed> = Vec::new();
        let view = run.view;
        let mut rejected: Vec<Rejected> = Vec::new();
        let mut gone: Vec<String> = std::mem::take(&mut removed);
        outcome.removed += gone.len();
        let mut handled = 0usize;
        for item in items.into_iter().flatten() {
            handled += 1;
            match item {
                Item::Parsed(p) => parsed.push(*p),
                Item::Rejected(r) => {
                    // A file that held symbols and is now rejected counts as removed.
                    outcome.removed += usize::from(by_path.get(r.rel.as_str()).is_some_and(|s| s.indexed));
                    gone.push(r.rel.clone());
                    rejected.push(r);
                }
            }
        }
        done += handled;
        let progress = (done, total);
        let failed: Vec<(String, String)> = parsed.iter().filter_map(|p| p.error.clone().map(|e| (p.rel.clone(), e))).collect();
        let n = run.db.write(move |tx| apply_batch(tx, view, &gone, &parsed, &rejected, progress))?;
        if let Some(log) = run.error_log {
            for (rel, message) in failed {
                log.submit(move |tx| sql::log_file_error(tx, &rel, &message, now_ms()));
            }
        }
        run.writes.fetch_add(n, Ordering::Relaxed);
        if handled < chunk.len() {
            stopped = true;
            break;
        }
    }
    let state = if stopped { "partial" } else { "ready" };
    run.db.write(move |tx| {
        let was = sql::meta_get(tx, "state")?;
        if worked || was.as_deref() != Some(state) {
            sql::set_state(tx, state, "")?;
            if !stopped {
                sql::meta_set(tx, "built_at", &now_ms().to_string())?;
            }
        }
        Ok(())
    })?;
    Ok(outcome)
}

fn parse_batch(
    root: &Path,
    chunk: &[&StatFile],
    stop: &AtomicBool,
    reads: &AtomicU64,
    parses: &AtomicU64,
    cache: Option<&ParseCache>,
    blobs: Option<&Blobs<'_>>,
) -> Vec<Option<Item>> {
    let n = chunk.len();
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(8)
        .min(n);
    let slots: Vec<Mutex<Option<Item>>> = (0..n).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let work = || {
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                break;
            }
            let item = parse_one(root, chunk[i], reads, parses, cache, blobs);
            if let Ok(mut slot) = slots[i].lock() {
                *slot = Some(item);
            }
        }
    };
    if threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(work);
            }
        });
    }
    slots
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_default())
        .collect()
}

fn parse_one(
    root: &Path,
    f: &StatFile,
    reads: &AtomicU64,
    parses: &AtomicU64,
    cache: Option<&ParseCache>,
    blobs: Option<&Blobs<'_>>,
) -> Item {
    if let Some(hit) = blobs.and_then(|b| b.cached(f)) {
        let blob = blobs.and_then(|b| b.blob(&f.rel));
        return Item::Parsed(Box::new(Parsed {
            rel: f.rel.clone(),
            lang: f.lang,
            hash: hit.hash,
            blob,
            lines: i64::from(hit.lines),
            mtime: f.mtime,
            size: f.size,
            error: hit.extracted.error,
            facts: hit.extracted.facts,
        }));
    }
    reads.fetch_add(1, Ordering::Relaxed);
    let Some(w) = read_walked(root, f) else {
        return Item::Rejected(Rejected { rel: f.rel.clone(), mtime: f.mtime, size: f.size });
    };
    let text = String::from_utf8_lossy(&w.bytes);
    let extracted = extract_cached(cache, &w.hash, w.lang, &text, parses);
    if let Some(b) = blobs {
        b.link(f, &w.hash, w.lines);
    }
    let blob = match blobs.and_then(|b| b.blob(&w.rel)) {
        Some(blob) => blob,
        None => crate::links::blob::blob_of(&w.bytes, crate::links::blob::object_format(root)),
    };
    Item::Parsed(Box::new(Parsed {
        rel: w.rel,
        lang: w.lang,
        hash: w.hash,
        blob: Some(blob),
        lines: i64::from(w.lines),
        mtime: f.mtime,
        size: f.size,
        error: extracted.error,
        facts: extracted.facts,
    }))
}

/// Names a file can resolve through: call names, receivers, imported names, and (U+0001-marked) import-path words.
pub(crate) fn mentions(facts: &FileFacts) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for c in &facts.calls {
        out.insert(c.name.clone());
        if let Some(r) = &c.recv {
            out.insert(last_ident(r).to_string());
        }
    }
    for im in &facts.imports {
        for (imported, _) in &im.names {
            if imported != "*" {
                out.insert(imported.clone());
            }
        }
        for tok in source_tokens(&im.source) {
            out.insert(format!("\u{1}{tok}"));
        }
    }
    out.extend(facts.type_uses.iter().map(|t| t.name.clone()));
    for i in &facts.impls {
        out.insert(i.type_name.clone());
        out.insert(i.trait_name.clone());
    }
    for t in &facts.tests {
        if let Some(n) = t.name.strip_prefix("test_").or_else(|| t.name.strip_prefix("Test"))
            && !n.is_empty()
        {
            out.insert(n.to_string());
        }
    }
    out
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(['/', '\\', ':', '.', '"']).filter(|t| !t.is_empty())
}

fn source_tokens(source: &str) -> Vec<String> {
    let mut out: Vec<String> = words(source).map(str::to_string).collect();
    if source.starts_with('.') {
        out.push(".".into());
    }
    out
}

/// The words an import path of another file would need to contain to resolve to `path`.
fn path_tokens(path: &str) -> Vec<String> {
    let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = base.rsplit_once('.').map_or(base, |(s, _)| s);
    let mut out: Vec<String> = words(stem).map(str::to_string).collect();
    if let Some(last) = dir.rsplit('/').next() {
        out.extend(words(last).map(str::to_string));
    }
    if dir.is_empty() {
        out.push(".".to_string());
    }
    if matches!(stem, "index" | "mod" | "lib" | "main" | "__init__") {
        out.extend([".", "crate", "self", "super"].map(str::to_string));
    }
    out
}

pub(crate) fn save_mentions(
    tx: &Transaction,
    view: i64,
    path: &str,
    names: &BTreeSet<String>,
) -> teff_store::Result<()> {
    tx.prepare_cached("DELETE FROM index_mentions WHERE view = ?1 AND file = ?2")?
        .execute(params![view, path])?;
    let mut ins = tx.prepare_cached("INSERT OR IGNORE INTO index_mentions (name, view, file) VALUES (?1, ?2, ?3)")?;
    for n in names {
        ins.execute(params![n, view, path])?;
    }
    Ok(())
}

#[derive(Clone, PartialEq)]
struct OldSym {
    id: String,
    name: String,
    qualified: String,
    kind: String,
    signature: String,
    start_line: i64,
    end_line: i64,
    exported: bool,
}

impl OldSym {
    fn of(s: &Symbol) -> Self {
        Self {
            id: s.id.0.clone(),
            name: s.name.clone(),
            qualified: s.qualified.clone(),
            kind: s.kind.as_str().to_string(),
            signature: s.signature.clone(),
            start_line: i64::from(s.start_line),
            end_line: i64::from(s.end_line),
            exported: s.exported,
        }
    }

    /// What other files can see of a symbol.
    fn visible(&self) -> (&str, &str, &str, bool) {
        (&self.name, &self.qualified, &self.kind, self.exported)
    }
}

fn old_symbols(tx: &Transaction, view: i64, path: &str) -> teff_store::Result<Vec<OldSym>> {
    let mut stmt = tx.prepare_cached(
        "SELECT id, name, qualified, kind, signature, start_line, end_line, exported
         FROM symbols WHERE view = ?1 AND file = ?2",
    )?;
    let rows = stmt
        .query_map(params![view, path], |r| {
            Ok(OldSym {
                id: r.get(0)?,
                name: r.get(1)?,
                qualified: r.get(2)?,
                kind: r.get(3)?,
                signature: r.get(4)?,
                start_line: r.get(5)?,
                end_line: r.get(6)?,
                exported: r.get::<_, i64>(7)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Ids for the symbols of one file, or `None` when two of its symbols collided and one was rehashed.
fn ids_for(file: &str, facts: &FileFacts) -> Option<Vec<String>> {
    let mut rows: Vec<IdRow> = facts
        .symbols
        .iter()
        .map(|s| IdRow::new(file, &s.qualified, s.kind))
        .collect();
    assign(&mut rows);
    let mut seen: HashMap<(&str, SymbolKind), u32> = HashMap::new();
    for (row, s) in rows.iter().zip(&facts.symbols) {
        let occurrence = seen
            .entry((s.qualified.as_str(), s.kind))
            .and_modify(|c| *c += 1)
            .or_insert(1);
        if row.identity != natural_identity(file, &s.qualified, s.kind, *occurrence) {
            return None;
        }
    }
    Some(rows.into_iter().map(|r| r.id).collect())
}

struct Changed<'a> {
    parsed: &'a Parsed,
    ids: Vec<String>,
    refs: String,
    symbols: Vec<Symbol>,
}

/// One transaction: the removed files out, the parsed files in, edges fixed up, rejected files noted. Returns the rows written.
pub(crate) fn apply_batch(
    tx: &Transaction,
    view: i64,
    removed: &[String],
    parsed: &[Parsed],
    rejected: &[Rejected],
    progress: (usize, usize),
) -> teff_store::Result<u64> {
    let mut writes = apply_changes(tx, view, removed, parsed, progress)?;
    let now = now_ms();
    for r in rejected {
        sql::upsert_file(
            tx,
            view,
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
            now,
        )?;
        writes += 1;
    }
    Ok(writes)
}

fn apply_changes(
    tx: &Transaction,
    view: i64,
    removed: &[String],
    parsed: &[Parsed],
    progress: (usize, usize),
) -> teff_store::Result<u64> {
    sql::meta_set(tx, "done", &progress.0.to_string())?;
    sql::meta_set(tx, "total", &progress.1.to_string())?;
    sql::set_state(tx, "building", "")?;
    let collisions = sql::meta_get(tx, "collisions")?.is_some_and(|v| v != "0");
    let mut writes = 0u64;

    // Files whose bytes did not change only get their stat refreshed.
    let mut changed_in: Vec<&Parsed> = Vec::new();
    for p in parsed {
        let same: Option<(Option<String>, bool)> = tx
            .query_row(
                "SELECT hash, lang IS NOT NULL FROM index_files WHERE view = ?1 AND path = ?2",
                params![view, &p.rel],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        if let Some((Some(hash), true)) = same
            && hash == p.hash
        {
            tx.execute(
                // A racy file (stamped within 2 s of its index time) gets a fresh index time so it stops being re-read.
                "UPDATE index_files SET mtime = ?3, size = ?4, dirty = 0,
                   indexed_at = CASE WHEN abs(indexed_at - ?3 / 1000000) < 2000 THEN ?5 ELSE indexed_at END
                 WHERE view = ?1 AND path = ?2",
                params![view, p.rel, p.mtime, p.size, now_ms()],
            )?;
            writes += 1;
        } else {
            changed_in.push(p);
        }
    }

    if collisions && (!changed_in.is_empty() || !removed.is_empty()) {
        let owned: Vec<Parsed> = changed_in.iter().map(|p| (*p).clone()).collect();
        return Ok(writes + apply_full(tx, view, removed, &owned)?);
    }

    // What the batch replaces.
    let mut old: HashMap<String, Vec<OldSym>> = HashMap::new();
    let mut was_indexed: HashMap<String, bool> = HashMap::new();
    for path in removed.iter().chain(changed_in.iter().map(|p| &p.rel)) {
        old.insert(path.clone(), old_symbols(tx, view, path)?);
        let indexed: i64 = tx.query_row(
            "SELECT count(*) FROM index_files WHERE view = ?1 AND path = ?2 AND lang IS NOT NULL",
            params![view, path],
            |r| r.get(0),
        )?;
        was_indexed.insert(path.clone(), indexed > 0);
    }

    // New ids; any collision sends the batch to the full recompute.
    let mut changed: Vec<Changed<'_>> = Vec::with_capacity(changed_in.len());
    let mut claimed: HashMap<String, &str> = HashMap::new();
    for p in &changed_in {
        let Some(ids) = ids_for(&p.rel, &p.facts) else {
            return full_instead(tx, view, removed, &changed_in, writes);
        };
        for id in &ids {
            let other: Option<String> = tx
                .prepare_cached("SELECT file FROM symbols WHERE view = ?1 AND id = ?2")?
                .query_row(params![view, id], |r| r.get(0))
                .optional()?;
            let clash = other.is_some_and(|f| f != p.rel);
            if clash || claimed.insert(id.clone(), p.rel.as_str()).is_some_and(|f| f != p.rel) {
                return full_instead(tx, view, removed, &changed_in, writes);
            }
        }
        let refs = sql::refs_json(&p.facts, &ids);
        let symbols = p
            .facts
            .symbols
            .iter()
            .zip(&ids)
            .map(|(s, id)| Symbol {
                id: SymbolId(id.clone()),
                file: p.rel.clone(),
                lang: p.lang,
                name: s.name.clone(),
                qualified: s.qualified.clone(),
                kind: s.kind,
                signature: s.signature.clone(),
                start_line: s.start_line,
                end_line: s.end_line,
                exported: s.exported,
                rank: 0.0,
            })
            .collect();
        changed.push(Changed {
            parsed: p,
            ids,
            refs,
            symbols,
        });
    }

    // Which names other files may resolve differently, and whether the graph changed shape.
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut graph_changed = false;
    let mut compare = |before: &[OldSym], after: &[OldSym]| {
        let b: HashMap<&str, &OldSym> = before.iter().map(|s| (s.id.as_str(), s)).collect();
        let a: HashMap<&str, &OldSym> = after.iter().map(|s| (s.id.as_str(), s)).collect();
        for (id, o) in &b {
            match a.get(id) {
                None => {
                    graph_changed = true;
                    if o.exported {
                        names.insert(o.name.clone());
                    }
                }
                Some(n) => {
                    if o.exported != n.exported {
                        graph_changed = true;
                    }
                    if o.visible() != n.visible() && (o.exported || n.exported) {
                        names.insert(o.name.clone());
                        names.insert(n.name.clone());
                    }
                }
            }
        }
        for (id, n) in &a {
            if !b.contains_key(id) {
                graph_changed = true;
                if n.exported {
                    names.insert(n.name.clone());
                }
            }
        }
    };
    for path in removed {
        compare(&old[path], &[]);
    }
    for c in &changed {
        let after: Vec<OldSym> = c.symbols.iter().map(OldSym::of).collect();
        compare(&old[&c.parsed.rel], &after);
    }
    let mut tokens: BTreeSet<String> = BTreeSet::new();
    for path in removed.iter().filter(|p| was_indexed[*p]) {
        tokens.extend(path_tokens(path));
    }
    for c in &changed {
        if !was_indexed[&c.parsed.rel] {
            tokens.extend(path_tokens(&c.parsed.rel));
        }
    }

    // Writes: removed files, then the changed ones.
    for path in removed {
        tx.execute("DELETE FROM symbols WHERE view = ?1 AND file = ?2", params![view, path])?;
        tx.execute("DELETE FROM index_files WHERE view = ?1 AND path = ?2", params![view, path])?;
        super::tags::replace(tx, view, path, &[])?;
        writes += 1 + old[path].len() as u64;
    }
    let now = now_ms();
    for c in &changed {
        let p = c.parsed;
        sql::upsert_file(
            tx,
            view,
            &WriteFile {
                path: p.rel.clone(),
                lang: Some(p.lang.as_str().to_string()),
                hash: Some(p.hash.clone()),
                lines: Some(p.lines),
                refs: Some(c.refs.clone()),
                error: p.error.clone(),
                mtime: Some(p.mtime),
                size: Some(p.size),
                dirty: 0,
                symbols: Vec::new(),
            },
            now,
        )?;
        if let Some(blob) = &p.blob {
            let extraction = Extraction(Extracted { facts: p.facts.clone(), error: p.error.clone() });
            super::facts::put(tx, blob, p.lang, &extraction, now)?;
        }
        writes += 1;
        let before = &old[&p.rel];
        let keep: HashSet<&str> = c.ids.iter().map(String::as_str).collect();
        for o in before.iter().filter(|o| !keep.contains(o.id.as_str())) {
            tx.prepare_cached("DELETE FROM symbols WHERE view = ?1 AND id = ?2")?
                .execute(params![view, &o.id])?;
            writes += 1;
        }
        let before_by_id: HashMap<&str, &OldSym> =
            before.iter().map(|o| (o.id.as_str(), o)).collect();
        for s in &c.symbols {
            if before_by_id.get(s.id.0.as_str()) != Some(&&OldSym::of(s)) {
                sql::upsert_symbol(tx, view, s)?;
                writes += 1;
            }
        }
        super::tags::replace(tx, view, &p.rel, &p.facts.tags)?;
        let own = mentions(&p.facts);
        save_mentions(tx, view, &p.rel, &own)?;
        writes += own.len() as u64;
    }

    // Files whose edges may change: the changed ones and the ones that mention what changed.
    let removed_set: HashSet<&str> = removed.iter().map(String::as_str).collect();
    let mut affected: BTreeSet<String> = changed.iter().map(|c| c.parsed.rel.clone()).collect();
    {
        let mut stmt = tx.prepare_cached("SELECT file FROM index_mentions WHERE view = ?1 AND name = ?2")?;
        for key in names.iter().cloned().chain(tokens.iter().map(|t| format!("\u{1}{t}"))) {
            let files = stmt
                .query_map(params![view, key], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            affected.extend(files.into_iter().filter(|f| !removed_set.contains(f.as_str())));
        }
    }
    let universe = DbUniverse::new(tx, view);
    for path in removed.iter().chain(&affected) {
        let stored = if removed_set.contains(path.as_str()) { None } else { load_view(tx, view, path)? };
        let new_edges = stored.map_or_else(BTreeSet::new, |stored| {
            let mut edges = resolve::relations(&stored.as_view(), &universe);
            edges.retain(|e| e.rel != EdgeKind::Implements);
            unique(edges).into_iter().collect()
        });
        let n = write_diff(tx, view, &stored_edges(tx, view, path)?, &new_edges)?;
        graph_changed |= n > 0;
        writes += n;
    }
    if !changed.is_empty() || !removed.is_empty() {
        let n = sync_implements(tx, view, &universe)?;
        graph_changed |= n > 0;
        writes += n;
    }
    universe.finish()?;
    if graph_changed {
        sql::meta_set(tx, "rank_dirty", "1")?;
    }
    Ok(writes)
}

fn full_instead(
    tx: &Transaction,
    view: i64,
    removed: &[String],
    changed: &[&Parsed],
    writes: u64,
) -> teff_store::Result<u64> {
    let owned: Vec<Parsed> = changed.iter().map(|p| (*p).clone()).collect();
    Ok(writes + apply_full(tx, view, removed, &owned)?)
}

/// The edges one file emits, except `implements`, whose source may be a symbol of another file.
fn stored_edges(tx: &Transaction, view: i64, path: &str) -> teff_store::Result<BTreeSet<Edge>> {
    let mut stmt = tx.prepare_cached(
        "SELECT caller, rel, callee, origin FROM edges
         WHERE view = ?1 AND rel IN ('contains','calls','imports','uses-type','tests')
           AND caller IN (SELECT id FROM symbols WHERE view = ?1 AND file = ?2 UNION ALL SELECT ?3)
         UNION ALL
         SELECT caller, rel, callee, origin FROM edges
         WHERE view = ?1 AND rel = 'tests' AND caller >= ?4 AND caller < ?5",
    )?;
    let rows = stmt
        .query_map(params![view, path, format!("f:{path}"), format!("{path}#"), format!("{path}$")], edge_row)?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    Ok(rows)
}

fn edge_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Edge> {
    let rel: String = r.get(1)?;
    let origin: String = r.get(3)?;
    Ok(Edge {
        src: r.get(0)?,
        rel: EdgeKind::parse(&rel).unwrap_or(EdgeKind::Calls),
        dst: r.get(2)?,
        origin: if origin == "inferred" { EdgeOrigin::Inferred } else { EdgeOrigin::Extracted },
    })
}

/// Turns the stored `old` edges into `new`; returns the rows written.
fn write_diff(tx: &Transaction, view: i64, old: &BTreeSet<Edge>, new: &BTreeSet<Edge>) -> teff_store::Result<u64> {
    let mut writes = 0;
    for e in old.difference(new) {
        tx.prepare_cached("DELETE FROM edges WHERE view = ?1 AND caller = ?2 AND rel = ?3 AND callee = ?4")?
            .execute(params![view, e.src, e.rel.as_str(), e.dst])?;
        writes += 1;
    }
    for e in new.difference(old) {
        sql::insert_edge(tx, view, e)?;
        writes += 1;
    }
    Ok(writes)
}

/// Rebuilds the view's `implements` edges from every file that has an impl.
fn sync_implements(tx: &Transaction, view: i64, universe: &DbUniverse<'_>) -> teff_store::Result<u64> {
    let paths = tx
        .prepare_cached(
            "SELECT path FROM index_files WHERE view = ?1 AND lang IS NOT NULL AND refs LIKE '%\"impls\":[{%'",
        )?
        .query_map([view], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut new = BTreeSet::new();
    for path in paths {
        let Some(mut stored) = load_view(tx, view, &path)? else {
            continue;
        };
        stored.facts.calls.clear();
        stored.facts.type_uses.clear();
        stored.facts.tests.clear();
        let edges = resolve::relations(&stored.as_view(), universe);
        new.extend(edges.into_iter().filter(|e| e.rel == EdgeKind::Implements));
    }
    let old = tx
        .prepare_cached("SELECT caller, rel, callee, origin FROM edges WHERE view = ?1 AND rel = 'implements'")?
        .query_map([view], edge_row)?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    write_diff(tx, view, &old, &unique(new).into_iter().collect())
}

/// One stored file as resolution needs it.
struct StoredView {
    path: String,
    lang: Lang,
    symbols: Vec<IndexedSym>,
    facts: FileFacts,
}

impl StoredView {
    fn as_view(&self) -> FileView<'_> {
        FileView {
            path: &self.path,
            lang: self.lang,
            symbols: &self.symbols,
            facts: &self.facts,
        }
    }
}

fn indexed_sym(r: &rusqlite::Row<'_>) -> rusqlite::Result<IndexedSym> {
    let kind: String = r.get(3)?;
    Ok(IndexedSym {
        id: r.get(0)?,
        name: r.get(1)?,
        qualified: r.get(2)?,
        kind: SymbolKind::from_str(&kind).unwrap_or(SymbolKind::Function),
        exported: r.get::<_, i64>(4)? != 0,
    })
}

fn load_view(tx: &Transaction, view: i64, path: &str) -> teff_store::Result<Option<StoredView>> {
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT lang, refs FROM index_files WHERE view = ?1 AND path = ?2 AND lang IS NOT NULL",
            params![view, path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((lang, refs)) = row else {
        return Ok(None);
    };
    let Some(lang) = Lang::from_str(&lang).or_else(|| Lang::from_path(path)) else {
        return Ok(None);
    };
    let symbols = {
        let mut stmt = tx.prepare_cached(
            "SELECT id, name, qualified, kind, exported FROM symbols
             WHERE view = ?1 AND file = ?2 ORDER BY start_line, id",
        )?;
        stmt.query_map(params![view, path], indexed_sym)?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let stored = refs
        .as_deref()
        .and_then(sql::parse_refs)
        .unwrap_or(StoredRefs {
            calls: Vec::new(),
            imports: Vec::new(),
        });
    let index_of: HashMap<&str, usize> = symbols
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.as_str(), i))
        .collect();
    let calls = stored
        .calls
        .iter()
        .map(|c| RawCall {
            caller_idx: if c.in_id.is_empty() {
                None
            } else {
                index_of.get(c.in_id.as_str()).copied()
            },
            name: c.name.clone(),
            recv: c.recv.clone(),
            line: c.line,
            byte: 0,
        })
        .collect();
    let imports = stored
        .imports
        .into_iter()
        .map(|im| RawImport {
            source: im.source,
            names: im
                .names
                .into_iter()
                .map(|[a, b]| (a, b))
                .collect(),
        })
        .collect();
    let mut facts = FileFacts {
        symbols: Vec::new(),
        calls,
        imports,
        type_uses: Vec::new(),
        impls: Vec::new(),
        tests: Vec::new(),
        tags: Vec::new(),
    };
    let ids: Vec<&str> = symbols.iter().map(|s| s.id.as_str()).collect();
    sql::add_typed(refs.as_deref(), &ids, &mut facts);
    Ok(Some(StoredView {
        path: path.to_string(),
        lang,
        symbols,
        facts,
    }))
}

/// The rest of the index as resolution asks for it, read from the open transaction.
struct DbUniverse<'a> {
    c: &'a Connection,
    view: i64,
    paths: RefCell<HashMap<String, bool>>,
    in_file: RefCell<HashMap<String, Vec<IndexedSym>>>,
    named: RefCell<HashMap<String, Vec<IndexedSym>>>,
    with_ext: RefCell<HashMap<String, Vec<String>>>,
    err: RefCell<Option<rusqlite::Error>>,
}

impl<'a> DbUniverse<'a> {
    fn new(c: &'a Connection, view: i64) -> Self {
        Self {
            c,
            view,
            paths: RefCell::default(),
            in_file: RefCell::default(),
            named: RefCell::default(),
            with_ext: RefCell::default(),
            err: RefCell::default(),
        }
    }

    fn keep<T: Default>(&self, r: rusqlite::Result<T>) -> T {
        r.unwrap_or_else(|e| {
            self.err.borrow_mut().get_or_insert(e);
            T::default()
        })
    }

    /// Fails with the first database error a lookup hit.
    fn finish(self) -> teff_store::Result<()> {
        match self.err.into_inner() {
            Some(e) => Err(e.into()),
            None => Ok(()),
        }
    }

    fn paths_like(&self, pattern: &str) -> Vec<String> {
        let found = (|| {
            let mut stmt = self.c.prepare_cached(
                "SELECT path FROM index_files
                 WHERE view = ?1 AND lang IS NOT NULL AND path LIKE ?2 ESCAPE '\\'",
            )?;
            stmt.query_map(params![self.view, pattern], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })();
        self.keep(found)
    }
}

fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

impl Universe for DbUniverse<'_> {
    fn has_path(&self, path: &str) -> bool {
        if let Some(v) = self.paths.borrow().get(path) {
            return *v;
        }
        let found = self
            .c
            .query_row(
                "SELECT count(*) FROM index_files WHERE view = ?1 AND path = ?2 AND lang IS NOT NULL",
                params![self.view, path],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0);
        let found = self.keep(found);
        self.paths.borrow_mut().insert(path.to_string(), found);
        found
    }

    fn paths_with_ext(&self, ext: &str) -> Vec<String> {
        if let Some(v) = self.with_ext.borrow().get(ext) {
            return v.clone();
        }
        let mut v = self.paths_like(&format!("%{}", like_escape(ext)));
        v.retain(|p| p.ends_with(ext));
        self.with_ext.borrow_mut().insert(ext.to_string(), v.clone());
        v
    }

    fn paths_in_dir(&self, dir: &str) -> Vec<String> {
        let pattern = if dir.is_empty() {
            "%".to_string()
        } else {
            format!("{}/%", like_escape(dir))
        };
        let mut v = self.paths_like(&pattern);
        v.retain(|p| p.rsplit_once('/').map_or("", |(d, _)| d) == dir);
        v
    }

    fn exported_in(&self, path: &str) -> Vec<IndexedSym> {
        if let Some(v) = self.in_file.borrow().get(path) {
            return v.clone();
        }
        let found = (|| {
            let mut stmt = self.c.prepare_cached(
                "SELECT id, name, qualified, kind, exported FROM symbols
                 WHERE view = ?1 AND file = ?2 AND exported = 1",
            )?;
            stmt.query_map(params![self.view, path], indexed_sym)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })();
        let found = self.keep(found);
        self.in_file.borrow_mut().insert(path.to_string(), found.clone());
        found
    }

    fn exported_named(&self, name: &str) -> Vec<IndexedSym> {
        if let Some(v) = self.named.borrow().get(name) {
            return v.clone();
        }
        let found = (|| {
            let mut stmt = self.c.prepare_cached(
                "SELECT id, name, qualified, kind, exported FROM symbols
                 WHERE view = ?1 AND name = ?2 AND exported = 1",
            )?;
            stmt.query_map(params![self.view, name], indexed_sym)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })();
        let found = self.keep(found);
        self.named.borrow_mut().insert(name.to_string(), found.clone());
        found
    }
}
