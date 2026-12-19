//! The whole index computed in memory: the recompute path when ids may change and the reference the tests compare to.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64};

use rusqlite::Transaction;
use teff_store::now_ms;

use super::edge::Edge;
use super::extract::{Extracted, FileFacts, RawSymbol, StoredRefs};
use super::gitblob::Blobs;
use super::ids::{self, IdRow, assign};
use super::incr::{Parsed, mentions, save_mentions};
use super::lang::Lang;
use super::parse_cache::{Extraction, ParseCache, extract_cached};
use super::resolve::{self, FileView, IndexedSym};
use super::sql::{self, WriteFile};
use super::walk::{IndexOptions, read_walked, walk_stat};
use super::{Symbol, SymbolId, rank};

pub(crate) struct FileSnap {
    pub path: String,
    pub lang: Lang,
    pub hash: Option<String>,
    pub lines: i64,
    pub error: Option<String>,
    pub facts: FileFacts,
    pub mtime: Option<i64>,
    pub size: Option<i64>,
    pub dirty: i64,
}

/// Files, edges and the number of symbols whose id had to be rehashed after a collision.
pub(crate) fn materialize(
    mut snap: Vec<FileSnap>,
    with_rank: bool,
) -> (Vec<WriteFile>, Vec<Edge>, usize) {
    snap.sort_by(|a, b| a.path.cmp(&b.path));
    let mut rows: Vec<IdRow> = Vec::new();
    let mut index: Vec<(usize, usize)> = Vec::new(); // (file_idx, symbol_idx)
    for (fi, f) in snap.iter().enumerate() {
        for (si, s) in f.facts.symbols.iter().enumerate() {
            rows.push(IdRow::new(&f.path, &s.qualified, s.kind));
            index.push((fi, si));
        }
    }
    assign(&mut rows);
    let rehashed = rehashed_count(&rows);

    let mut ids_per_file: Vec<Vec<String>> = snap
        .iter()
        .map(|f| vec![String::new(); f.facts.symbols.len()])
        .collect();
    for (k, (fi, si)) in index.iter().enumerate() {
        ids_per_file[*fi][*si] = rows[k].id.clone();
    }

    let mut write_files = Vec::with_capacity(snap.len());
    let mut views_syms: Vec<Vec<IndexedSym>> = Vec::with_capacity(snap.len());
    let mut rank_in: Vec<(String, bool)> = Vec::new();

    for (fi, f) in snap.iter().enumerate() {
        let mut symbols = Vec::new();
        let mut view = Vec::new();
        for (si, s) in f.facts.symbols.iter().enumerate() {
            let id = ids_per_file[fi][si].clone();
            symbols.push(Symbol {
                id: SymbolId(id.clone()),
                file: f.path.clone(),
                lang: f.lang,
                name: s.name.clone(),
                qualified: s.qualified.clone(),
                kind: s.kind,
                signature: s.signature.clone(),
                start_line: s.start_line,
                end_line: s.end_line,
                exported: s.exported,
                rank: 0.0,
            });
            view.push(IndexedSym {
                id: id.clone(),
                name: s.name.clone(),
                qualified: s.qualified.clone(),
                kind: s.kind,
                exported: s.exported,
            });
            rank_in.push((id, s.exported));
        }
        let refs_json = sql::refs_json(&f.facts, &ids_per_file[fi]);
        write_files.push(WriteFile {
            path: f.path.clone(),
            lang: Some(f.lang.as_str().to_string()),
            hash: f.hash.clone(),
            lines: Some(f.lines),
            refs: Some(refs_json),
            error: f.error.clone(),
            mtime: f.mtime,
            size: f.size,
            dirty: f.dirty,
            symbols,
        });
        views_syms.push(view);
    }

    let views: Vec<FileView<'_>> = snap
        .iter()
        .enumerate()
        .map(|(i, f)| FileView {
            path: &f.path,
            lang: f.lang,
            symbols: &views_syms[i],
            facts: &f.facts,
        })
        .collect();
    let edges = unique(resolve::relations_all(&views));
    if with_rank {
        let calls: Vec<(String, String)> = resolve::resolve(&views).into_iter().collect();
        let ranks = rank::rank(&rank_in, &calls);
        for f in &mut write_files {
            for s in &mut f.symbols {
                if let Some(r) = ranks.get(&s.id.0) {
                    s.rank = *r;
                }
            }
        }
    }
    (write_files, edges, rehashed)
}

/// One edge per (src, rel, dst); `extracted` wins over `inferred`.
pub(crate) fn unique(edges: BTreeSet<Edge>) -> Vec<Edge> {
    let mut edges: Vec<Edge> = edges.into_iter().collect();
    edges.dedup_by(|next, kept| next.src == kept.src && next.rel == kept.rel && next.dst == kept.dst);
    edges
}

/// Rows whose id is not the one their (file, qualified, kind, occurrence) hashes to.
fn rehashed_count(rows: &[IdRow]) -> usize {
    let mut seen: HashMap<(&str, &str, &str), u32> = HashMap::new();
    let mut n = 0;
    for row in rows {
        let k = (row.file.as_str(), row.qualified.as_str(), row.kind.as_str());
        let occurrence = seen.entry(k).and_modify(|c| *c += 1).or_insert(1);
        let natural = natural_identity(&row.file, &row.qualified, row.kind, *occurrence);
        if row.identity != natural {
            n += 1;
        }
    }
    n
}

pub(crate) fn natural_identity(
    file: &str,
    qualified: &str,
    kind: super::lang::SymbolKind,
    occurrence: u32,
) -> String {
    if occurrence == 1 {
        ids::key(file, qualified, kind)
    } else {
        ids::keyed(file, qualified, kind, occurrence)
    }
}

/// Recomputes every stored file (removed ones out, parsed ones replacing theirs) and writes it back whole.
pub(crate) fn apply_full(
    tx: &Transaction,
    view: i64,
    removed: &[String],
    parsed: &[Parsed],
) -> teff_store::Result<u64> {
    let stored_files = sql::all_files(tx, view)?;
    let mut by_file: HashMap<String, Vec<Symbol>> = HashMap::new();
    for s in sql::find_rows(tx, view)? {
        by_file.entry(s.file.clone()).or_default().push(s);
    }
    let touched: std::collections::HashSet<&str> = removed
        .iter()
        .map(String::as_str)
        .chain(parsed.iter().map(|p| p.rel.as_str()))
        .collect();
    let mut snap: Vec<FileSnap> = Vec::new();
    for row in stored_files {
        if touched.contains(row.path.as_str()) {
            continue;
        }
        let Some(lang) = row
            .lang
            .as_deref()
            .and_then(Lang::from_str)
            .or_else(|| Lang::from_path(&row.path))
        else {
            continue;
        };
        let facts = if row.error.is_some() {
            FileFacts {
                symbols: Vec::new(),
                calls: Vec::new(),
                imports: Vec::new(),
                type_uses: Vec::new(),
                impls: Vec::new(),
                tests: Vec::new(),
                tags: Vec::new(),
            }
        } else {
            let syms = by_file.remove(&row.path).unwrap_or_default();
            let raws: Vec<RawSymbol> = syms.iter().map(sql::raw_from_symbol).collect();
            let id_of: Vec<(String, usize)> = syms
                .iter()
                .enumerate()
                .map(|(i, s)| (s.id.0.clone(), i))
                .collect();
            let mut facts = row
                .refs
                .as_deref()
                .and_then(sql::parse_refs)
                .unwrap_or(StoredRefs {
                    calls: Vec::new(),
                    imports: Vec::new(),
                })
                .into_facts(raws, &id_of);
            let ids: Vec<&str> = id_of.iter().map(|(id, _)| id.as_str()).collect();
            sql::add_typed(row.refs.as_deref(), &ids, &mut facts);
            facts
        };
        snap.push(FileSnap {
            path: row.path,
            lang,
            hash: row.hash,
            lines: row.lines.unwrap_or(0),
            error: row.error,
            facts,
            mtime: row.mtime,
            size: row.size,
            dirty: row.dirty,
        });
    }
    for p in parsed {
        snap.push(FileSnap {
            path: p.rel.clone(),
            lang: p.lang,
            hash: Some(p.hash.clone()),
            lines: p.lines,
            error: p.error.clone(),
            facts: p.facts.clone(),
            mtime: Some(p.mtime),
            size: Some(p.size),
            dirty: 0,
        });
    }
    let mentioned: Vec<(String, std::collections::BTreeSet<String>)> = snap
        .iter()
        .map(|f| (f.path.clone(), mentions(&f.facts)))
        .collect();
    let (files, edges, rehashed) = materialize(snap, false);
    let writes = files.iter().map(|f| 1 + f.symbols.len()).sum::<usize>() + edges.len();
    sql::replace_all(tx, view, &files, &edges, true)?;
    for path in removed {
        tx.execute("DELETE FROM index_files WHERE view = ?1 AND path = ?2", rusqlite::params![view, path])?;
        super::tags::replace(tx, view, path, &[])?;
    }
    for p in parsed {
        super::tags::replace(tx, view, &p.rel, &p.facts.tags)?;
        if let Some(blob) = &p.blob {
            let extraction = Extraction(Extracted { facts: p.facts.clone(), error: p.error.clone() });
            super::facts::put(tx, blob, p.lang, &extraction, now_ms())?;
        }
    }
    for (path, names) in &mentioned {
        save_mentions(tx, view, path, names)?;
    }
    sql::meta_set(tx, "collisions", &rehashed.to_string())?;
    Ok(writes as u64)
}

/// The dump text of the full algorithm over the tree on disk; the incremental engine must match it.
pub(crate) fn reference_dump(
    root: &Path,
    opts: &IndexOptions,
    cache: Option<&ParseCache>,
    is_git: bool,
) -> super::Result<String> {
    let walked = walk_stat(root, opts, &AtomicBool::new(false), &AtomicU64::new(0))?;
    let blobs = cache.map(|c| Blobs::load(root, opts, c, is_git, walked.iter()));
    let mut snap = Vec::new();
    for f in &walked {
        if let Some(hit) = blobs.as_ref().and_then(|b| b.cached(f)) {
            snap.push(FileSnap {
                path: f.rel.clone(),
                lang: f.lang,
                hash: Some(hit.hash),
                lines: i64::from(hit.lines),
                error: hit.extracted.error,
                facts: hit.extracted.facts,
                mtime: None,
                size: None,
                dirty: 0,
            });
            continue;
        }
        let Some(w) = read_walked(root, f) else {
            continue;
        };
        let text = String::from_utf8_lossy(&w.bytes).into_owned();
        let extracted = extract_cached(cache, &w.hash, w.lang, &text, &AtomicU64::new(0));
        if let Some(b) = &blobs {
            b.link(f, &w.hash, w.lines);
        }
        snap.push(FileSnap {
            path: w.rel,
            lang: w.lang,
            hash: Some(w.hash),
            lines: i64::from(w.lines),
            error: extracted.error,
            facts: extracted.facts,
            mtime: None,
            size: None,
            dirty: 0,
        });
    }
    let (files, mut edges, _) = materialize(snap, true);
    edges.sort_by(|a, b| (&a.src, a.rel.as_str(), &a.dst).cmp(&(&b.src, b.rel.as_str(), &b.dst)));
    let mut out = String::new();
    let mut symbols: Vec<&Symbol> = Vec::new();
    for f in &files {
        out.push_str(&sql::dump_file(
            &f.path,
            f.lang.as_deref(),
            f.hash.as_deref(),
            f.lines,
            f.refs.as_deref(),
            f.error.as_deref(),
        ));
        symbols.extend(f.symbols.iter());
    }
    symbols.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    for s in symbols {
        out.push_str(&sql::dump_symbol(
            [
                &s.id.0,
                &s.file,
                &s.name,
                &s.qualified,
                s.kind.as_str(),
                &s.signature,
            ],
            (i64::from(s.start_line), i64::from(s.end_line), i64::from(s.exported)),
            s.rank,
        ));
    }
    for e in &edges {
        out.push_str(&sql::dump_edge(&e.src, e.rel.as_str(), &e.dst, e.origin.as_str()));
    }
    Ok(out)
}
