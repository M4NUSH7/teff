//! One recall index over every store: `recall_rows` plus the FTS5 table `recall_fts` (24/02).

use std::collections::BTreeSet;
use std::sync::Arc;

use rusqlite::types::Value;
use rusqlite::params_from_iter;
use teff_store::Db;

mod rows;
pub mod sources;

use super::Result;
use super::store::{Trust, VerifyState};
use crate::config::RecallWeights;

/// What a recall row was built from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RecallKind {
    Decision,
    Summary,
    Memory,
    Commit,
}

impl RecallKind {
    /// The `kind` column and the `--kind` word: `Summary` is `turn`.
    pub fn as_str(self) -> &'static str {
        rows::kind_str(self)
    }

    pub fn parse(s: &str) -> Option<Self> {
        rows::parse_kind(s)
    }
}

/// The weighted key columns of a row (space-separated tokens each).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub path: String,
    pub symbol: String,
    pub tag: String,
    pub meta: String,
}

/// One recallable item; `id` uses the typed forms of 06 section 2.1 (`dec:`, `turn:`, `mem:`, `commit:`).
#[derive(Clone, Debug, PartialEq)]
pub struct RecallRow {
    pub id: String,
    pub kind: RecallKind,
    pub at: i64,
    pub line: String,
    pub body: String,
    pub keys: Keys,
    pub trust: Trust,
    pub verify: VerifyState,
    pub source_ref: String,
    pub valid_from: Option<i64>,
    pub valid_to: Option<i64>,
}

/// Filters of a recall query; empty or `None` means no filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub path: Option<String>,
    pub symbol: Option<String>,
    pub sot: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub role: Option<String>,
    pub run: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub as_of: Option<i64>,
    /// Rows of this trust are left out (step 0 leaves out `imported`).
    pub exclude_trust: Option<Trust>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub words: Vec<String>,
    pub filters: Filters,
    pub limit: usize,
    pub deep: bool,
    /// Match the words in the content columns only, never in `keys_meta` (a prompt is not a metadata search).
    pub content_only: bool,
}

/// One ranked hit: id, kind, date, tags, verify state, the one-line summary and the relevance.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: String,
    pub kind: RecallKind,
    pub at: i64,
    pub tags: Vec<String>,
    pub verify: VerifyState,
    pub line: String,
    /// `-bm25` of the word match, higher is better; 0 for a hit with no word match (newest rows, trigram).
    pub score: f64,
}

/// One message the deep search found: where it was said and the words around the match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageHit {
    pub session: String,
    pub turn: i64,
    pub at: i64,
    pub line: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReindexReport {
    pub rows: usize,
    pub full: bool,
}

/// Hits returned when a query leaves `limit` at 0.
pub(crate) const DEFAULT_LIMIT: usize = 10;
/// Most words one query carries.
const MAX_WORDS: usize = 32;

/// How the words of a query combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatchMode {
    /// Any word.
    #[default]
    Or,
    /// All words first, any word when no row holds all.
    AndThenOr,
}

/// How `query_with` matches: the word mode, stemming and the score floor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchOpts {
    pub mode: MatchMode,
    pub stem: bool,
    pub floor: bool,
}

impl MatchOpts {
    /// The options of the harness recall path.
    pub fn recall() -> Self {
        Self { mode: MatchMode::AndThenOr, stem: true, floor: true }
    }
}

// [SOT:mem:recall] S1: the recall index; `query` ranks with bm25 over `recall_fts` using `memory.recall.weights`.
pub struct RecallIndex {
    db: Arc<Db>,
    weights: RecallWeights,
    floor: f64,
}

/// A non-negative finite weight, else the default.
fn weight(w: f64, default: f64) -> f64 {
    if w.is_finite() && w >= 0.0 { w } else { default }
}

/// The FTS5 MATCH text: each word quoted, joined with OR; `None` without a word.
/// With `content_only` a column filter leaves out `keys_meta`.
fn match_text(words: &[String], content_only: bool) -> Option<String> {
    quoted_match_text(words, content_only, " OR ")
}

/// The FTS5 MATCH text of every quoted word space-separated (implicit AND).
fn and_match_text(words: &[String], content_only: bool) -> Option<String> {
    quoted_match_text(words, content_only, " ")
}

/// The FTS5 MATCH text: the quoted words joined with `joiner`, under a content column filter when `content_only`.
fn quoted_match_text(words: &[String], content_only: bool, joiner: &str) -> Option<String> {
    let quoted: Vec<String> = words
        .iter()
        .map(|w| w.trim())
        .filter(|w| !w.is_empty())
        .take(MAX_WORDS)
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    let text = quoted.join(joiner);
    (!quoted.is_empty()).then(|| {
        if content_only {
            format!("{{line body keys_path keys_symbol keys_tag}} : ({text})")
        } else {
            text
        }
    })
}

/// Singular form of a word for the trigram fallback (`decisions` -> `decision`, `queries` -> `query`).
fn singular(w: &str) -> String {
    let n = w.chars().count();
    if n > 4 && w.ends_with("ies") {
        format!("{}y", &w[..w.len() - 3])
    } else if n > 4 && ["ses", "xes", "zes", "ches", "shes"].iter().any(|e| w.ends_with(e)) {
        w[..w.len() - 2].to_string()
    } else if n > 3 && w.ends_with('s') && !w.ends_with("ss") {
        w[..w.len() - 1].to_string()
    } else {
        w.to_string()
    }
}

/// The trigram MATCH text: each word of three or more characters and its singular, quoted, joined with OR.
fn tri_match_text(words: &[String]) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for w in words.iter().map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).take(MAX_WORDS) {
        for t in [singular(&w), w] {
            if t.chars().count() >= 3 && !terms.contains(&t) {
                terms.push(t);
            }
        }
    }
    let quoted: Vec<String> = terms.iter().map(|t| format!("\"{}\"", t.replace('"', "\"\""))).collect();
    (!quoted.is_empty()).then(|| quoted.join(" OR "))
}

/// The WHERE conditions of a query's filters and their arguments, in order.
fn conditions(f: &Filters) -> (Vec<&'static str>, Vec<Value>) {
    let (mut conds, mut args) = (Vec::new(), Vec::new());
    let text = |s: &str| Value::Text(s.to_string());
    let mut add = |sql: &'static str, v: Value| {
        conds.push(sql);
        args.push(v);
    };
    if let Some(p) = &f.path {
        add("instr(' ' || r.keys_path, ' ' || ?) > 0", text(p));
    }
    if let Some(s) = &f.symbol {
        add("instr(' ' || r.keys_symbol || ' ', ' ' || ? || ' ') > 0", text(s));
    }
    if let Some(s) = &f.sot {
        add("instr(' ' || r.keys_tag || ' ', ' ' || ? || ' ') > 0", text(s));
    }
    if let Some(k) = &f.kind {
        let k = k.trim().to_lowercase();
        add("r.kind = ?", Value::Text(if k == "summary" { "turn".into() } else { k }));
    }
    if let Some(s) = &f.status {
        add("instr(lower(' ' || r.keys_meta || ' '), lower(' status:' || ? || ' ')) > 0", text(s));
    }
    if let Some(s) = &f.role {
        add("instr(lower(' ' || r.keys_meta || ' '), lower(' role:' || ? || ' ')) > 0", text(s));
    }
    if let Some(s) = &f.run {
        add("instr(lower(' ' || r.keys_meta || ' '), lower(' run:' || ? || ' ')) > 0", text(s));
    }
    if let Some(t) = f.since {
        add("r.at >= ?", Value::Integer(t));
    }
    if let Some(t) = f.until {
        add("r.at <= ?", Value::Integer(t));
    }
    if let Some(t) = f.as_of {
        add("(r.valid_from IS NULL OR r.valid_from <= ?)", Value::Integer(t));
    }
    if let Some(t) = f.exclude_trust {
        add("r.trust <> ?", text(t.as_str()));
    }
    (conds, args)
}

/// The find order rank of a hit: Memory 0, Summary 1, Commit 2, Decision 3, prompt rows 4.
fn kind_rank(h: &Hit) -> u8 {
    if h.id.starts_with("dec:") {
        return 4;
    }
    match h.kind {
        RecallKind::Memory => 0,
        RecallKind::Summary => 1,
        RecallKind::Commit => 2,
        RecallKind::Decision => 3,
    }
}

// [SOT:mem:prompt-leave-out] prompt rows leave when a record matched, unless a word names them.
pub fn leave_prompt_rows_out(hits: &mut Vec<Hit>, words: &[String]) {
    if !words.is_empty() && hits.iter().any(|h| !h.id.starts_with("dec:")) {
        hits.retain(|h| match h.id.strip_prefix("dec:") {
            Some(short) => words.iter().any(|w| w == &h.id || w == short),
            None => true,
        });
    }
}

type HitRow = (String, String, i64, String, String, String, Option<i64>, f64);

/// Hits from fetched rows; a row ended by the `as_of` day is tagged `superseded`.
fn to_hits(found: Vec<HitRow>, as_of: Option<i64>) -> Vec<Hit> {
    found
        .into_iter()
        .filter_map(|(id, kind, at, tags, verify, line, valid_to, score)| {
            let mut tags: Vec<String> = tags.split_whitespace().map(str::to_string).collect();
            if as_of.zip(valid_to).is_some_and(|(day, end)| end <= day) {
                tags.push("superseded".to_string());
            }
            let verify = VerifyState::parse(&verify).unwrap_or_default();
            Some(Hit { id, kind: RecallKind::parse(&kind)?, at, tags, verify, line, score })
        })
        .collect()
}

impl RecallIndex {
    pub fn new(db: Arc<Db>, weights: RecallWeights) -> Self {
        Self { db, weights, floor: 0.0 }
    }

    /// The same index with other bm25 weights.
    pub fn reweighted(&self, weights: RecallWeights) -> Self {
        Self { db: self.db.clone(), weights, floor: self.floor }
    }

    /// The same index with a score floor: with `MatchOpts::floor` a hit needs `-bm25 >= floor`.
    pub fn with_floor(mut self, floor: f64) -> Self {
        self.floor = floor;
        self
    }

    // [SOT:mem:query] S1: the word query with its mode, stemming and score floor.
    /// Ranked hits matched as `opts` say; `query` is the default options.
    pub fn query_with(&self, q: &Query, opts: &MatchOpts) -> Result<Vec<Hit>> {
        self.db.flush()?;
        let (conds, filter_args) = conditions(&q.filters);
        let as_of = q.filters.as_of;
        let limit = if q.limit == 0 { DEFAULT_LIMIT } else { q.limit };
        let any = match_text(&q.words, q.content_only);
        if any.is_none() && conds.is_empty() {
            return Ok(Vec::new());
        }
        if opts.stem {
            self.ensure_stem()?;
        }
        let table = if opts.stem { "recall_stem" } else { "recall_fts" };
        // a query with no word ignores the floor
        let floor = (opts.floor && any.is_some()).then_some(self.floor);
        let filter: String = conds.iter().map(|c| format!(" AND {c}")).collect();
        let mut hits = Vec::new();
        if let Some(any) = &any {
            if opts.mode == MatchMode::AndThenOr
                && let Some(all) = and_match_text(&q.words, q.content_only)
            {
                hits = to_hits(self.scored(table, &all, &conds, &filter_args, limit, floor)?, as_of);
            }
            if hits.is_empty() {
                hits = to_hits(self.scored(table, any, &conds, &filter_args, limit, floor)?, as_of);
            }
        } else {
            let mut args: Vec<Value> = filter_args.clone();
            args.push(Value::Integer(limit as i64));
            let sql = format!(
                "SELECT r.id, r.kind, r.at, r.keys_tag, r.verify, r.line, r.valid_to, 0.0
                 FROM recall_rows r WHERE 1 = 1{filter} ORDER BY r.at DESC, r.id LIMIT ?"
            );
            hits = to_hits(self.fetch(&sql, &args)?, as_of);
        }
        // the trigram fallback runs only when the main query leaves fewer than 3 hits; its hits go after
        if !opts.stem && hits.len() < 3 && hits.len() < limit && let Some(tri) = tri_match_text(&q.words) {
            let mut args: Vec<Value> = vec![Value::Text(tri)];
            args.extend(filter_args);
            args.push(Value::Integer(limit as i64));
            let sql = format!(
                "SELECT r.id, r.kind, r.at, r.keys_tag, r.verify, r.line, r.valid_to, 0.0
                 FROM recall_tri t JOIN recall_rows r ON r.rowid = t.rowid AND r.id = t.id
                 WHERE recall_tri MATCH ?{filter} ORDER BY bm25(recall_tri), r.at DESC, r.id LIMIT ?"
            );
            self.ensure_tri()?;
            for hit in to_hits(self.fetch(&sql, &args)?, as_of) {
                if hits.len() < limit && !hits.iter().any(|h| h.id == hit.id) {
                    hits.push(hit);
                }
            }
        }
        super::stale::order(&self.db, &mut hits);
        // [SOT:mem:kind-rank] records rank above prompt rows
        hits.sort_by_key(kind_rank);
        Ok(hits)
    }

    pub fn upsert(&self, r: &RecallRow) -> Result<()> {
        let r = r.clone();
        Ok(self.db.write(move |tx| Ok(rows::upsert_in(tx, &r)?))?)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        Ok(self.db.write(move |tx| {
            tx.execute("DELETE FROM recall_rows WHERE id = ?1", [&id])?;
            Ok(())
        })?)
    }

    /// Ranked hits (bm25 over the weighted columns, newest first on ties); with no word, the newest rows.
    /// Fewer than 3 hits add trigram hits after them (partial paths, plurals).
    pub fn query(&self, q: &Query) -> Result<Vec<Hit>> {
        self.query_with(q, &MatchOpts::default())
    }

    /// Rows matched by `text` in `table`, ranked by the query's own weights; under `floor`, weak hits are dropped.
    fn scored(
        &self,
        table: &str,
        text: &str,
        conds: &[&'static str],
        filter_args: &[Value],
        limit: usize,
        floor: Option<f64>,
    ) -> Result<Vec<HitRow>> {
        let bm25 = self.bm25(table);
        let filter: String = conds.iter().map(|c| format!(" AND {c}")).collect();
        let mut args: Vec<Value> = vec![Value::Text(text.to_string())];
        args.extend(filter_args.iter().cloned());
        args.push(Value::Integer(limit as i64));
        let sql = format!(
            "SELECT r.id, r.kind, r.at, r.keys_tag, r.verify, r.line, r.valid_to, {bm25}
             FROM {table} f JOIN recall_rows r ON r.rowid = f.rowid
             WHERE {table} MATCH ?{filter} ORDER BY {bm25}, r.at DESC, r.id LIMIT ?"
        );
        let found = self.db.read(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get::<_, f64>(7)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        Ok(found
            .into_iter()
            .filter(|row| match floor {
                Some(floor) => -row.7 >= floor,
                None => true,
            })
            .map(|(id, kind, at, tags, verify, line, valid_to, bm25)| (id, kind, at, tags, verify, line, valid_to, -bm25))
            .collect())
    }

    /// The bm25 rank of `table`, built from the weights of this index.
    fn bm25(&self, table: &str) -> String {
        let (w, d) = (&self.weights, RecallWeights::default());
        format!(
            "bm25({table}, {:?}, {:?}, {:?}, {:?}, {:?}, {:?})",
            weight(w.line, d.line),
            weight(w.body, d.body),
            weight(w.keys_path, d.keys_path),
            weight(w.keys_symbol, d.keys_symbol),
            weight(w.keys_tag, d.keys_tag),
            weight(w.keys_meta, d.keys_meta)
        )
    }

    fn fetch(&self, sql: &str, args: &[Value]) -> Result<Vec<HitRow>> {
        Ok(self.db.read(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?)
    }

    /// Creates and fills the trigram table on first use.
    fn ensure_tri(&self) -> Result<()> {
        let ready = self.db.read(|c| {
            Ok(c.query_row(&format!("SELECT count(*) = 4 FROM sqlite_master WHERE name IN {}", rows::TRI_OBJECTS), [], |r| r.get::<_, bool>(0))?)
        })?;
        if !ready {
            self.db.write(|tx| {
                if rows::ensure_tri(tx)? {
                    rows::tri_fill(tx)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Creates and fills the stemmed table on first use.
    fn ensure_stem(&self) -> Result<()> {
        let ready = self.db.read(|c| {
            Ok(c.query_row(&format!("SELECT count(*) = 4 FROM sqlite_master WHERE name IN {}", rows::STEM_OBJECTS), [], |r| r.get::<_, bool>(0))?)
        })?;
        if !ready {
            self.db.write(|tx| {
                if rows::ensure_stem(tx)? {
                    rows::stem_fill(tx)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    // [SOT:mem:recall] `--deep`: message hits from `messages_fts`, after the index hits, within the same limit.
    /// Messages matching the words of `q`, at most `limit` minus the `taken` index hits; none when a filter names something messages lack.
    pub fn deep(&self, q: &Query, taken: usize) -> Result<Vec<MessageHit>> {
        let f = &q.filters;
        let index_only = [&f.path, &f.symbol, &f.sot, &f.kind, &f.status, &f.role, &f.run].iter().any(|v| v.is_some());
        let limit = if q.limit == 0 { DEFAULT_LIMIT } else { q.limit };
        let room = limit.saturating_sub(taken);
        let Some(text) = match_text(&q.words, false).filter(|_| !index_only && room > 0) else {
            return Ok(Vec::new());
        };
        self.db.flush()?;
        let mut args = vec![Value::Text(text)];
        let mut cond = String::new();
        for (sql, v) in [("m.created_at >= ?", f.since), ("m.created_at <= ?", f.until)] {
            if let Some(v) = v {
                cond.push_str(&format!(" AND {sql}"));
                args.push(Value::Integer(v));
            }
        }
        // Several messages of one turn are one hit, so read more rows than the room.
        args.push(Value::Integer(room.saturating_mul(4) as i64));
        let sql = format!(
            "SELECT m.session_id, m.turn, m.created_at, snippet(messages_fts, 0, '', '', ' ... ', 24)
             FROM messages_fts f JOIN messages m ON m.rowid = f.rowid
             WHERE messages_fts MATCH ?{cond} ORDER BY bm25(messages_fts), m.created_at DESC, m.id LIMIT ?"
        );
        let found: Vec<MessageHit> = self.db.read(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
                Ok(MessageHit { session: r.get(0)?, turn: r.get(1)?, at: r.get(2)?, line: r.get(3)? })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        let mut seen = BTreeSet::new();
        Ok(found.into_iter().filter(|h| seen.insert((h.session.clone(), h.turn))).take(room).collect())
    }

    /// Refills the rows of the four stores: full drops them first, incremental reads past each watermark.
    pub fn reindex(&self, full: bool) -> Result<ReindexReport> {
        Ok(self.db.write(move |tx| {
            if full {
                for s in &rows::SOURCES {
                    // archive rows have no source to rebuild from: a full reindex keeps them
                    tx.execute("DELETE FROM recall_rows WHERE kind = ?1 AND id NOT GLOB 'archive:*'", [s.kind])?;
                    tx.execute("DELETE FROM recall_meta WHERE source = ?1", [s.name])?;
                }
            }
            let created = rows::ensure_tri(tx)?;
            // a table just created is filled before the refresh writes reach its triggers
            if rows::ensure_stem(tx)? {
                rows::stem_fill(tx)?;
            }
            let mut count = 0;
            for s in &rows::SOURCES {
                let from: i64 = tx
                    .query_row("SELECT watermark FROM recall_meta WHERE source = ?1", [s.name], |r| r.get(0))
                    .unwrap_or(0);
                let written = rows::refresh(tx, s, from)?;
                count += written.len();
                tx.execute(
                    "INSERT INTO recall_meta (source, watermark) VALUES (?1, ?2)
                     ON CONFLICT(source) DO UPDATE SET watermark = excluded.watermark",
                    rusqlite::params![s.name, rows::top(tx, s)?],
                )?;
            }
            if full {
                tx.execute("INSERT INTO recall_fts(recall_fts) VALUES ('rebuild')", [])?;
            }
            // the triggers keep the trigram table in step; refill whole only when they were just created, repair a drifted count
            if created {
                rows::tri_fill(tx)?;
            } else if rows::tri_drifted(tx)? {
                rows::tri_repair(tx)?;
            }
            // the stemmed table is rebuilt on a full reindex, else repaired on a drifted count
            if full {
                rows::stem_fill(tx)?;
            } else if rows::stem_drifted(tx)? {
                rows::stem_repair(tx)?;
            }
            Ok(ReindexReport { rows: count, full })
        })?)
    }

    /// Two-letter words a query may keep: the tags the rows carry and the code index's symbols.
    pub fn short_keys(&self) -> Result<BTreeSet<String>> {
        self.db.flush()?;
        Ok(self.db.read(|c| {
            let mut out = BTreeSet::new();
            let mut stmt = c.prepare("SELECT DISTINCT keys_tag FROM recall_rows WHERE keys_tag <> ''")?;
            for tags in stmt.query_map([], |r| r.get::<_, String>(0))? {
                out.extend(tags?.split_whitespace().filter(|t| t.chars().count() == 2).map(str::to_lowercase));
            }
            let mut stmt = c.prepare("SELECT DISTINCT lower(name) FROM cited_symbols WHERE length(name) = 2")?;
            for name in stmt.query_map([], |r| r.get::<_, String>(0))? {
                out.insert(name?);
            }
            Ok(out)
        })?)
    }
}

