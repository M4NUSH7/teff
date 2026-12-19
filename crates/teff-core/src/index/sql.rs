//! Read and write the index tables.

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use teff_store::rows::{self, ErrorRow};
use teff_store::{Result, new_id, now_ms};

use super::edge::Edge;
use super::extract::{FileFacts, RawImpl, RawSymbol, RawTest, RawTypeUse, StoredRefs};
use super::lang::{Lang, SymbolKind};
use super::{Symbol, SymbolId};

/// The layout this code writes; an older database is cleared once and rebuilt.
pub(crate) const SCHEMA: &str = "2";

pub(crate) struct FileRow {
    pub path: String,
    pub lang: Option<String>,
    pub hash: Option<String>,
    pub lines: Option<i64>,
    pub dirty: i64,
    pub refs: Option<String>,
    pub error: Option<String>,
    pub mtime: Option<i64>,
    pub size: Option<i64>,
}

/// The columns change detection needs; no `refs`.
pub(crate) struct StoredFile {
    pub path: String,
    pub indexed: bool,
    pub mtime: Option<i64>,
    pub size: Option<i64>,
    pub dirty: bool,
    /// When the row was written (ms); the racy-clean rule compares it with `mtime`.
    pub indexed_at: Option<i64>,
}

pub(crate) fn meta_get(c: &Connection, key: &str) -> Result<Option<String>> {
    Ok(c.query_row("SELECT value FROM index_meta WHERE key = ?1", [key], |r| r.get(0))
        .optional()?)
}

pub(crate) fn meta_set(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO index_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// `Ok(true)` at the current layout, `Ok(false)` when `migrate` must run.
pub(crate) fn schema_ok(c: &Connection) -> Result<bool> {
    let n: i64 = c.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='index_files'",
        [],
        |r| r.get(0),
    )?;
    if n == 0 {
        return Ok(false);
    }
    let meta: i64 = c.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='index_meta'",
        [],
        |r| r.get(0),
    )?;
    if meta == 0 {
        return Ok(false);
    }
    Ok(meta_get(c, "schema")?.as_deref() == Some(SCHEMA)
        && c.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'symbols_view_qual_rev'",
            [],
            |r| r.get::<_, i64>(0),
        )? > 0)
}

/// Clears an older layout once and marks the current schema, so it is rebuilt.
pub(crate) fn migrate(tx: &Transaction) -> Result<()> {
    tx.execute_batch(
        "DELETE FROM edges; DELETE FROM symbols; DELETE FROM index_files;
         CREATE INDEX IF NOT EXISTS symbols_view_qual_rev ON symbols(view, qual_rev);",
    )?;
    meta_set(tx, "rank_dirty", "0")?;
    meta_set(tx, "collisions", "0")?;
    meta_set(tx, "schema", SCHEMA)
}

/// Records the index state (`off`, `skipped`, `building`, `partial`, `ready`) and the reason shown with it.
pub(crate) fn set_state(tx: &Transaction, state: &str, reason: &str) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID",
    )?;
    meta_set(tx, "state", state)?;
    meta_set(tx, "reason", reason)
}

pub(crate) fn rank_dirty(c: &Connection) -> Result<bool> {
    Ok(meta_get(c, "rank_dirty")?.as_deref() == Some("1"))
}

/// Whether a build is writing batches now; ranks are not recomputed until it ends.
pub(crate) fn is_building(c: &Connection) -> Result<bool> {
    Ok(meta_get(c, "state")?.as_deref() == Some("building"))
}

pub(crate) fn clear_all(tx: &Transaction, view: i64) -> Result<()> {
    tx.execute("DELETE FROM edges WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM symbols WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_files WHERE view = ?1", [view])?;
    meta_set(tx, "rank_dirty", "0")?;
    meta_set(tx, "collisions", "0")
}

/// Every stored file row, or only the marked ones when `dirty_only`.
pub(crate) fn stored_files(c: &Connection, view: i64, dirty_only: bool) -> Result<Vec<StoredFile>> {
    let mut stmt = c.prepare(if dirty_only {
        "SELECT path, lang IS NOT NULL, mtime, size, dirty, indexed_at FROM index_files WHERE view = ?1 AND dirty = 1"
    } else {
        "SELECT path, lang IS NOT NULL, mtime, size, dirty, indexed_at FROM index_files WHERE view = ?1"
    })?;
    let rows = stmt
        .query_map([view], |r| {
            Ok(StoredFile {
                path: r.get(0)?,
                indexed: r.get::<_, i64>(1)? != 0,
                mtime: r.get(2)?,
                size: r.get(3)?,
                dirty: r.get::<_, i64>(4)? != 0,
                indexed_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every indexed file with its stored references (the full-recompute path only).
pub(crate) fn all_files(c: &Connection, view: i64) -> Result<Vec<FileRow>> {
    let mut stmt = c.prepare(
        "SELECT path, lang, hash, lines, dirty, refs, error, mtime, size
         FROM index_files WHERE view = ?1 AND lang IS NOT NULL ORDER BY path",
    )?;
    let rows = stmt
        .query_map([view], |r| {
            Ok(FileRow {
                path: r.get(0)?,
                lang: r.get(1)?,
                hash: r.get(2)?,
                lines: r.get(3)?,
                dirty: r.get(4)?,
                refs: r.get(5)?,
                error: r.get(6)?,
                mtime: r.get(7)?,
                size: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) fn caller_count_of(c: &Connection, view: i64, id: &str) -> Result<usize> {
    let n: i64 = c.query_row(
        "SELECT count(*) FROM edges WHERE view = ?1 AND callee = ?2 AND rel = 'calls'",
        params![view, id],
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

const SYMBOL_SELECT: &str = "SELECT s.id, s.file, s.name, s.qualified, s.kind, s.signature, s.start_line, s.end_line,
                s.exported, s.rank, f.lang
         FROM symbols s JOIN index_files f ON f.view = s.view AND f.path = s.file";

fn map_symbol(r: &rusqlite::Row<'_>) -> rusqlite::Result<Symbol> {
    let kind_s: String = r.get(4)?;
    let file: String = r.get(1)?;
    let lang_s: Option<String> = r.get(10)?;
    Ok(Symbol {
        id: SymbolId(r.get(0)?),
        lang: lang_s
            .as_deref()
            .and_then(Lang::from_str)
            .or_else(|| Lang::from_path(&file))
            .unwrap_or(Lang::Rust),
        file,
        name: r.get(2)?,
        qualified: r.get(3)?,
        kind: SymbolKind::from_str(&kind_s).unwrap_or(SymbolKind::Function),
        signature: r.get(5)?,
        start_line: r.get::<_, i64>(6)? as u32,
        end_line: r.get::<_, i64>(7)? as u32,
        exported: r.get::<_, i64>(8)? != 0,
        rank: r.get(9)?,
    })
}

/// Symbols (with their file's language) under a caller-supplied tail: `JOIN`, `WHERE`, `ORDER BY`, `LIMIT`.
pub(crate) fn symbols_where(
    c: &Connection,
    sql_suffix: &str,
    params: Vec<Value>,
) -> Result<Vec<Symbol>> {
    let mut stmt = c.prepare(&format!("{SYMBOL_SELECT} {sql_suffix}"))?;
    let rows = stmt
        .query_map(params_from_iter(params), map_symbol)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Load symbols and attach lang from index_files.
pub(crate) fn symbols_with_lang(
    c: &Connection,
    sql_suffix: &str,
    key: Option<&str>,
) -> Result<Vec<Symbol>> {
    symbols_where(
        c,
        sql_suffix,
        key.map(|k| Value::Text(k.to_string())).into_iter().collect(),
    )
}

pub(crate) fn find_rows(c: &Connection, view: i64) -> Result<Vec<Symbol>> {
    symbols_with_lang(c, &format!("WHERE s.view = {view} ORDER BY s.file, s.start_line, s.id"), None)
}

fn reversed(s: &str) -> String {
    s.chars().rev().collect()
}

/// The first string past every string that starts with `prefix`.
fn prefix_end(prefix: &str) -> String {
    format!("{prefix}\u{10FFFF}")
}

fn limit_value(limit: usize) -> Value {
    Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX))
}

/// The columns `find` matches on, as stored for a symbol.
pub(crate) fn name_lc(name: &str) -> String {
    name.to_ascii_lowercase()
}

pub(crate) fn qual_rev(qualified: &str) -> String {
    reversed(&qualified.to_ascii_lowercase())
}

/// The SQL tail of one `find` tier (1 exact name, 2 qualified suffix, 3 name prefix, 4 signature); `q` is lower-cased.
fn tier_query(tier: u8, view: i64, q: &str, raw: &str, limit: usize) -> (String, Vec<Value>) {
    let text = |s: &str| Value::Text(s.to_string());
    match tier {
        1 => (
            format!("WHERE s.view = {view} AND s.name_lc = ?1 ORDER BY (s.name = ?2) DESC, s.rank DESC, s.id LIMIT ?3"),
            vec![text(q), text(raw), limit_value(limit)],
        ),
        2 => {
            let (eq, colons, dot) = (
                reversed(q),
                reversed(&format!("::{q}")),
                reversed(&format!(".{q}")),
            );
            (
                format!(
                    "WHERE s.view = {view} AND s.qual_rev >= ?1 AND s.qual_rev < ?2
                        AND (s.qual_rev = ?3 OR (s.qual_rev >= ?4 AND s.qual_rev < ?5)
                            OR (s.qual_rev >= ?6 AND s.qual_rev < ?7))
                 ORDER BY s.rank DESC, s.id LIMIT ?8"
                ),
                vec![
                    text(&eq),
                    text(&prefix_end(&eq)),
                    text(&eq),
                    text(&colons),
                    text(&prefix_end(&colons)),
                    text(&dot),
                    text(&prefix_end(&dot)),
                    limit_value(limit),
                ],
            )
        }
        3 => (
            format!("WHERE s.view = {view} AND s.name_lc >= ?1 AND s.name_lc < ?2 ORDER BY s.rank DESC, s.id LIMIT ?3"),
            vec![text(q), text(&prefix_end(q)), limit_value(limit)],
        ),
        _ if q.chars().count() >= 3 => (
            format!(
                "WHERE s.view = {view} AND s.id IN (SELECT id FROM symbols_tri WHERE symbols_tri MATCH ?1)
                   AND instr(lower(s.signature), ?2) > 0
             ORDER BY s.rank DESC, s.id LIMIT ?3"
            ),
            vec![
                text(&format!("signature : \"{}\"", q.replace('"', "\"\""))),
                text(q),
                limit_value(limit),
            ],
        ),
        _ => (
            format!("WHERE s.view = {view} AND instr(lower(s.signature), ?1) > 0 ORDER BY s.rank DESC, s.id LIMIT ?2"),
            vec![text(q), limit_value(limit)],
        ),
    }
}

/// At most `limit` symbols of one `find` tier, in the order `find` returns them.
pub(crate) fn find_tier(
    c: &Connection,
    view: i64,
    tier: u8,
    q: &str,
    raw: &str,
    limit: usize,
) -> Result<Vec<Symbol>> {
    let (suffix, params) = tier_query(tier, view, q, raw, limit);
    symbols_where(c, &suffix, params)
}

/// The query plan lines of every `find` tier.
pub(crate) fn find_plans(c: &Connection, view: i64, q: &str, raw: &str, limit: usize) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for tier in 1..=4u8 {
        let (suffix, params) = tier_query(tier, view, q, raw, limit);
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {SYMBOL_SELECT} {suffix}"))?;
        let lines = stmt
            .query_map(params_from_iter(params), |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.extend(lines.into_iter().map(|l| format!("tier {tier}: {l}")));
    }
    Ok(out)
}

/// The symbols of `scope` (a file or folder prefix), best first, and how many the scope holds.
pub(crate) fn ranked_in_scope(
    c: &Connection,
    view: i64,
    scope: Option<&str>,
    limit: usize,
) -> Result<(Vec<Symbol>, usize)> {
    let (filter, mut params): (&str, Vec<Value>) = match scope {
        Some(scope) => {
            let prefix = scope.trim_end_matches('/');
            let dir = format!("{prefix}/");
            (
                "AND (s.file = ?1 OR (s.file >= ?2 AND s.file < ?3))",
                vec![
                    Value::Text(prefix.to_string()),
                    Value::Text(dir.clone()),
                    Value::Text(prefix_end(&dir)),
                ],
            )
        }
        None => ("", Vec::new()),
    };
    let total: i64 = c.query_row(
        &format!("SELECT count(*) FROM symbols s WHERE s.view = {view} {filter}"),
        params_from_iter(params.clone()),
        |r| r.get(0),
    )?;
    let n = params.len();
    params.push(limit_value(limit));
    let top = symbols_where(
        c,
        &format!("WHERE s.view = {view} {filter} ORDER BY s.rank DESC, s.id LIMIT ?{}", n + 1),
        params,
    )?;
    Ok((top, total as usize))
}

/// PageRank over the stored graph, written back where it differs.
pub(crate) fn recompute_ranks(tx: &Transaction, view: i64) -> Result<()> {
    if !rank_dirty(tx)? {
        return Ok(());
    }
    let ids = {
        let mut stmt = tx.prepare("SELECT id, exported FROM symbols WHERE view = ?1")?;
        stmt.query_map([view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let edges = {
        let mut stmt = tx.prepare("SELECT caller, callee FROM edges WHERE view = ?1 AND rel = 'calls'")?;
        stmt.query_map([view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let ranks = super::rank::rank(&ids, &edges);
    {
        let mut upd = tx.prepare("UPDATE symbols SET rank = ?1 WHERE view = ?3 AND id = ?2 AND rank != ?1")?;
        for (id, rank) in &ranks {
            upd.execute(params![rank, id, view])?;
        }
    }
    meta_set(tx, "rank_dirty", "0")
}

pub(crate) fn mark_dirty_path(tx: &Transaction, view: i64, path: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO index_files (view, path, dirty) VALUES (?1, ?2, 1)
         ON CONFLICT(view, path) DO UPDATE SET dirty = 1",
        params![view, path],
    )?;
    Ok(())
}

pub(crate) struct WriteFile {
    pub path: String,
    pub lang: Option<String>,
    pub hash: Option<String>,
    pub lines: Option<i64>,
    pub refs: Option<String>,
    pub error: Option<String>,
    pub mtime: Option<i64>,
    pub size: Option<i64>,
    pub dirty: i64,
    pub symbols: Vec<Symbol>,
}

pub(crate) fn log_file_error(tx: &Transaction, path: &str, msg: &str, now: i64) -> Result<()> {
    let row = ErrorRow {
        id: new_id(),
        session_id: None,
        kind: "internal".into(),
        code: Some("index".into()),
        message: msg.to_string(),
        context: Some(format!("{{\"path\":\"{}\"}}", path.replace('"', "\\\""))),
        created_at: now,
    };
    rows::insert_error(tx, &row)
}

/// Inserts or updates a file row; a re-indexed file keeps its symbol rows (see [`upsert_symbol`]).
pub(crate) fn upsert_file(tx: &Transaction, view: i64, f: &WriteFile, now: i64) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO index_files (view, path, lang, hash, lines, dirty, refs, error, indexed_at, mtime, size)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(view, path) DO UPDATE SET lang = excluded.lang, hash = excluded.hash,
           lines = excluded.lines, dirty = excluded.dirty, refs = excluded.refs,
           error = excluded.error, indexed_at = excluded.indexed_at,
           mtime = excluded.mtime, size = excluded.size",
    )?
    .execute(params![
        view,
        f.path,
        f.lang,
        f.hash,
        f.lines,
        f.dirty,
        f.refs,
        f.error,
        now,
        f.mtime,
        f.size,
    ])?;
    Ok(())
}

/// Inserts a symbol, or updates the row with its id and leaves its rank alone.
pub(crate) fn upsert_symbol(tx: &Transaction, view: i64, s: &Symbol) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO symbols (view, id, file, name, qualified, kind, signature, start_line, end_line, exported, rank, name_lc, qual_rev)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?12)
         ON CONFLICT(view, id) DO UPDATE SET file = excluded.file, name = excluded.name,
           qualified = excluded.qualified, kind = excluded.kind, signature = excluded.signature,
           start_line = excluded.start_line, end_line = excluded.end_line,
           exported = excluded.exported, name_lc = excluded.name_lc, qual_rev = excluded.qual_rev",
    )?
    .execute(params![
        view,
        s.id.0,
        s.file,
        s.name,
        s.qualified,
        s.kind.as_str(),
        s.signature,
        s.start_line as i64,
        s.end_line as i64,
        s.exported as i64,
        name_lc(&s.name),
        qual_rev(&s.qualified),
    ])?;
    Ok(())
}

/// Replaces every indexed file, symbol and edge (dirty-only rows stay); used when ids may have changed.
pub(crate) fn replace_all(
    tx: &Transaction,
    view: i64,
    files: &[WriteFile],
    edges: &[Edge],
    ranks_dirty: bool,
) -> Result<()> {
    tx.execute("DELETE FROM edges WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM symbols WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_files WHERE view = ?1 AND lang IS NOT NULL", [view])?;
    let now = now_ms();
    for f in files {
        upsert_file(tx, view, f, now)?;
        for s in &f.symbols {
            upsert_symbol(tx, view, s)?;
        }
    }
    for e in edges {
        insert_edge(tx, view, e)?;
    }
    if ranks_dirty {
        meta_set(tx, "rank_dirty", "1")?;
    }
    Ok(())
}

/// Replaces the rows of one view from its materialized files and edges.
pub(crate) fn replace_view(
    tx: &Transaction,
    view: i64,
    files: &[WriteFile],
    edges: &[Edge],
) -> Result<()> {
    tx.execute("DELETE FROM tags WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_mentions WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM edges WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM symbols WHERE view = ?1", [view])?;
    tx.execute("DELETE FROM index_files WHERE view = ?1", [view])?;
    let now = now_ms();
    for f in files {
        upsert_file(tx, view, f, now)?;
        for s in &f.symbols {
            upsert_symbol(tx, view, s)?;
        }
    }
    for e in edges {
        insert_edge(tx, view, e)?;
    }
    meta_set(tx, "rank_dirty", "1")?;
    Ok(())
}

pub(crate) fn insert_edge(tx: &Transaction, view: i64, e: &Edge) -> Result<()> {
    tx.prepare_cached("INSERT OR IGNORE INTO edges (view, caller, rel, callee, origin) VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![view, e.src, e.rel.as_str(), e.dst, e.origin.as_str()])?;
    Ok(())
}

pub(crate) fn dump_tables(c: &Connection, view: i64) -> Result<String> {
    let mut out = String::new();
    {
        let mut stmt = c.prepare(
            "SELECT path, lang, hash, lines, refs, error FROM index_files
             WHERE view = ?1 AND lang IS NOT NULL ORDER BY path",
        )?;
        let mut rows = stmt.query([view])?;
        while let Some(r) = rows.next()? {
            let path: String = r.get(0)?;
            let lang: Option<String> = r.get(1)?;
            let hash: Option<String> = r.get(2)?;
            let lines: Option<i64> = r.get(3)?;
            let refs: Option<String> = r.get(4)?;
            let error: Option<String> = r.get(5)?;
            out.push_str(&dump_file(
                &path,
                lang.as_deref(),
                hash.as_deref(),
                lines,
                refs.as_deref(),
                error.as_deref(),
            ));
        }
    }
    {
        let mut stmt = c.prepare(
            "SELECT id, file, name, qualified, kind, signature, start_line, end_line, exported, rank
             FROM symbols WHERE view = ?1 ORDER BY id",
        )?;
        let mut rows = stmt.query([view])?;
        while let Some(r) = rows.next()? {
            let id: String = r.get(0)?;
            let file: String = r.get(1)?;
            let name: String = r.get(2)?;
            let qualified: String = r.get(3)?;
            let kind: String = r.get(4)?;
            let signature: String = r.get(5)?;
            let start: i64 = r.get(6)?;
            let end: i64 = r.get(7)?;
            let exported: i64 = r.get(8)?;
            let rank: f64 = r.get(9)?;
            out.push_str(&dump_symbol(
                [&id, &file, &name, &qualified, &kind, &signature],
                (start, end, exported),
                rank,
            ));
        }
    }
    {
        let mut stmt = c.prepare(
            "SELECT caller, rel, callee, origin FROM edges
             WHERE view = ?1 AND rel NOT IN ('tagged','changes-with') ORDER BY caller, rel, callee",
        )?;
        let mut rows = stmt.query([view])?;
        while let Some(r) = rows.next()? {
            let a: String = r.get(0)?;
            let rel: String = r.get(1)?;
            let b: String = r.get(2)?;
            let origin: String = r.get(3)?;
            out.push_str(&dump_edge(&a, &rel, &b, &origin));
        }
    }
    Ok(out)
}

pub(crate) fn dump_file(
    path: &str,
    lang: Option<&str>,
    hash: Option<&str>,
    lines: Option<i64>,
    refs: Option<&str>,
    error: Option<&str>,
) -> String {
    format!(
        "F\t{}\t{}\t{}\t{}\t{}\t{}\n",
        esc(path),
        esc(lang.unwrap_or("")),
        esc(hash.unwrap_or("")),
        lines.unwrap_or(0),
        esc(refs.unwrap_or("")),
        esc(error.unwrap_or("")),
    )
}

pub(crate) fn dump_symbol(
    text: [&str; 6],
    (start, end, exported): (i64, i64, i64),
    rank: f64,
) -> String {
    let [id, file, name, qualified, kind, signature] = text;
    format!(
        "S\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.9}\n",
        esc(id),
        esc(file),
        esc(name),
        esc(qualified),
        esc(kind),
        esc(signature),
        start,
        end,
        exported,
        rank
    )
}

pub(crate) fn dump_edge(a: &str, rel: &str, b: &str, origin: &str) -> String {
    format!("E\t{}\t{}\t{rel}\t{origin}\n", esc(a), esc(b))
}

fn esc(s: &str) -> String {
    s.replace('\t', "\\t").replace('\n', "\\n")
}

pub(crate) fn raw_from_symbol(s: &Symbol) -> RawSymbol {
    RawSymbol {
        name: s.name.clone(),
        qualified: s.qualified.clone(),
        kind: s.kind,
        signature: s.signature.clone(),
        start_line: s.start_line,
        end_line: s.end_line,
        start_byte: 0,
        end_byte: 0,
        exported: s.exported,
        body_hash: String::new(),
    }
}

pub(crate) fn parse_refs(s: &str) -> Option<StoredRefs> {
    serde_json::from_str(s).ok()
}

/// What the typed relations need beyond [`StoredRefs`]; symbols are named by id, empty for none.
#[derive(Default, Serialize, Deserialize)]
struct TypedRefs {
    #[serde(default)]
    type_uses: Vec<(String, String, u32)>,
    #[serde(default)]
    impls: Vec<RawImpl>,
    #[serde(default)]
    tests: Vec<(String, String, u32)>,
}

/// The `refs` column of a file: [`StoredRefs`] and [`TypedRefs`] in one object.
pub(crate) fn refs_json(facts: &FileFacts, ids: &[String]) -> String {
    #[derive(Serialize)]
    struct Refs {
        #[serde(flatten)]
        base: StoredRefs,
        #[serde(flatten)]
        typed: TypedRefs,
    }
    let id_at = |i: usize| ids.get(i).cloned();
    let typed = TypedRefs {
        type_uses: facts
            .type_uses
            .iter()
            .filter_map(|t| Some((id_at(t.user_idx?)?, t.name.clone(), t.line)))
            .collect(),
        impls: facts.impls.clone(),
        tests: facts
            .tests
            .iter()
            .map(|t| (t.symbol_idx.and_then(id_at).unwrap_or_default(), t.name.clone(), t.start_line))
            .collect(),
    };
    let refs = Refs { base: StoredRefs::from_facts(facts, ids), typed };
    serde_json::to_string(&refs).unwrap_or_else(|_| "{\"calls\":[],\"imports\":[]}".into())
}

/// Puts the stored type uses, impls and tests back into `facts`; `ids[i]` is the id of symbol `i`.
pub(crate) fn add_typed(refs: Option<&str>, ids: &[&str], facts: &mut FileFacts) {
    let typed: TypedRefs = refs.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    let index_of = |id: &str| ids.iter().position(|i| *i == id);
    facts.type_uses = typed
        .type_uses
        .into_iter()
        .filter_map(|(user, name, line)| Some(RawTypeUse { user_idx: Some(index_of(&user)?), name, line }))
        .collect();
    facts.impls = typed.impls;
    facts.tests = typed
        .tests
        .into_iter()
        .map(|(id, name, start_line)| RawTest { name, symbol_idx: index_of(&id), start_line })
        .collect();
}

pub(crate) fn is_indexed_row(c: &Connection, view: i64, path: &str) -> Result<bool> {
    let row: Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT error, lang FROM index_files WHERE view = ?1 AND path = ?2",
            params![view, path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(matches!(row, Some((None, Some(_)))))
}

/// The one status line `/context` shows: state, files, symbols, last build.
pub(crate) fn status_line(c: &Connection) -> Result<String> {
    let table: i64 = c.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='index_meta'",
        [],
        |r| r.get(0),
    )?;
    if table == 0 {
        return Ok("index: not built".into());
    }
    let state = meta_get(c, "state")?.unwrap_or_default();
    let reason = meta_get(c, "reason")?.unwrap_or_default();
    let files: i64 = c.query_row(
        "SELECT count(*) FROM index_files WHERE lang IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    let symbols: i64 = c.query_row("SELECT count(*) FROM symbols", [], |r| r.get(0))?;
    let number = |key: &str| -> Result<i64> {
        Ok(meta_get(c, key)?.and_then(|v| v.parse().ok()).unwrap_or(0))
    };
    Ok(match state.as_str() {
        "off" => format!("index: off ({reason})"),
        "skipped" => format!("index: skipped ({reason})"),
        "building" => format!(
            "index: building {} of {} files, {symbols} symbols",
            number("done")?,
            number("total")?
        ),
        "partial" => format!("index: partial, {files} files, {symbols} symbols (continues next launch)"),
        "ready" => format!(
            "index: ready, {files} files, {symbols} symbols, built {}",
            ago(now_ms() - number("built_at")?)
        ),
        _ => "index: not built".into(),
    })
}

fn ago(ms: i64) -> String {
    let secs = (ms / 1000).max(0);
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86_400),
    }
}
