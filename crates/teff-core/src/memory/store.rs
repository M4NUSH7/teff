//! The memory tables: reads, FTS retrieval, and the writes `/memory` and the compiler make.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use teff_store::{Db, StoreError, new_id, now_ms};

use super::hash::norm_sha;
use super::keywords::fts_query;
use super::ledger::{self, Known, Writer};
use super::{MAX_CONTENT, MemoryError, Result};
use crate::engine::enum_str;
use crate::protocol::Role;
use crate::sha::sha256_hex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryType {
    Fact,
    Convention,
    Preference,
    Decision,
    User,
    Reference,
}

impl MemoryType {
    pub const ALL: [MemoryType; 6] = [
        MemoryType::Fact,
        MemoryType::Convention,
        MemoryType::Preference,
        MemoryType::Decision,
        MemoryType::User,
        MemoryType::Reference,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MemoryType::Fact => "fact",
            MemoryType::Convention => "convention",
            MemoryType::Preference => "preference",
            MemoryType::Decision => "decision",
            MemoryType::User => "user",
            MemoryType::Reference => "reference",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == s.trim().to_lowercase())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Staleness {
    Fresh,
    Stale,
    Archived,
}

impl Staleness {
    pub fn as_str(self) -> &'static str {
        match self {
            Staleness::Fresh => "fresh",
            Staleness::Stale => "stale",
            Staleness::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Staleness::Fresh, Staleness::Stale, Staleness::Archived]
            .into_iter()
            .find(|t| t.as_str() == s)
    }
}

// [SOT:mem:trust] S2: who vouches for a memory (`memories.trust`); imported rows wait for the user's accept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    User,
    Harness,
    #[default]
    Model,
    Imported,
}

impl Trust {
    pub fn as_str(self) -> &'static str {
        match self {
            Trust::User => "user",
            Trust::Harness => "harness",
            Trust::Model => "model",
            Trust::Imported => "imported",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Trust::User, Trust::Harness, Trust::Model, Trust::Imported]
            .into_iter()
            .find(|t| t.as_str() == s)
    }
}

/// S2: whether a memory's citations were checked (`memories.verify`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyState {
    Verified,
    Unverified,
    Stale,
    #[default]
    Unchecked,
}

impl VerifyState {
    pub fn as_str(self) -> &'static str {
        match self {
            VerifyState::Verified => "verified",
            VerifyState::Unverified => "unverified",
            VerifyState::Stale => "stale",
            VerifyState::Unchecked => "unchecked",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [VerifyState::Verified, VerifyState::Unverified, VerifyState::Stale, VerifyState::Unchecked]
            .into_iter()
            .find(|t| t.as_str() == s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkKind {
    Related,
    Contradicts,
    Supersedes,
    Merged,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkKind::Related => "related",
            LinkKind::Contradicts => "contradicts",
            LinkKind::Supersedes => "supersedes",
            LinkKind::Merged => "merged",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [LinkKind::Related, LinkKind::Contradicts, LinkKind::Supersedes, LinkKind::Merged]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: String,
    pub content: String,
    pub kind: MemoryType,
    pub confidence: f32,
    /// Decision ids, and `session:turn` for turn summaries.
    pub sources: Vec<String>,
    pub supersedes: Option<String>,
    pub staleness: Staleness,
    pub sot_tags: Vec<String>,
    pub symbols: Vec<String>,
    pub origin: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub compiled_at: Option<i64>,
    pub deleted_at: Option<i64>,
    pub trust: Trust,
    pub verify: VerifyState,
    /// When the memory became true; its created time unless an import kept an older one.
    pub valid_from: i64,
    /// When a newer memory replaced it; none while it holds.
    pub valid_to: Option<i64>,
    /// Why the memory holds, at most 200 characters.
    pub why: Option<String>,
    /// SHA-256 of the normalised content.
    pub norm_sha: Option<String>,
    /// SHA-256 of the first cited file at write time.
    pub file_sha: Option<String>,
}

impl Memory {
    /// The last eight characters of the id: the random end of a time-ordered id.
    pub fn short_id(&self) -> &str {
        short_id(&self.id)
    }
}

pub fn short_id(id: &str) -> &str {
    &id[id.len().saturating_sub(8)..]
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewMemory {
    pub content: String,
    pub kind: MemoryType,
    pub confidence: f32,
    pub sources: Vec<String>,
    pub supersedes: Option<String>,
    pub staleness: Staleness,
    pub sot_tags: Vec<String>,
    pub symbols: Vec<String>,
    pub origin: Option<String>,
    /// Kept when set (import); the compile time otherwise.
    pub created_at: Option<i64>,
    /// Kept when set and free (import); a new id otherwise.
    pub id: Option<String>,
    /// Stamps `compiled_at`.
    pub compiled: bool,
    pub trust: Trust,
    pub verify: VerifyState,
    pub why: Option<String>,
    pub file_sha: Option<String>,
    /// Who wrote it; recorded in the ledger.
    pub writer: Writer,
}

impl NewMemory {
    pub fn new(content: &str, kind: MemoryType) -> Self {
        NewMemory {
            content: content.to_string(),
            kind,
            confidence: 1.0,
            sources: Vec::new(),
            supersedes: None,
            staleness: Staleness::Fresh,
            sot_tags: Vec::new(),
            symbols: Vec::new(),
            origin: None,
            created_at: None,
            id: None,
            compiled: false,
            trust: Trust::default(),
            verify: VerifyState::default(),
            why: None,
            file_sha: None,
            writer: Writer::default(),
        }
    }

    /// Names who writes this memory.
    pub fn by(mut self, writer: Writer) -> Self {
        self.writer = writer;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub kind: Option<MemoryType>,
    pub tag: Option<String>,
    pub staleness: Option<Staleness>,
    pub include_deleted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitKind {
    Memory,
    Decision,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub kind: HitKind,
    pub id: String,
    /// A memory's content, or a decision's prompt.
    pub text: String,
    pub tags: Vec<String>,
    /// BM25; lower is better.
    pub rank: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub source: String,
    pub target: String,
    pub kind: LinkKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentMemory {
    pub id: String,
    pub role: String,
    pub content: String,
    pub kind: String,
    pub sources: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Where the last finished compile run stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunMark {
    pub through_decision: Option<String>,
    pub through_summary_at: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct RunRecord {
    pub started_at: i64,
    pub mark: RunMark,
    pub created: usize,
    pub merged: usize,
    pub superseded: usize,
    pub report: String,
}

const COLS: &str = "m.id, m.content, m.type, m.confidence, m.sources, m.supersedes, m.staleness, \
                    m.sot_tags, m.symbols, m.origin, m.created_at, m.updated_at, m.compiled_at, m.deleted_at, \
                    m.trust, m.verify, m.valid_from, m.valid_to, m.why, m.norm_sha, m.file_sha";
/// The column after `COLS` in a query that selects one more value (the BM25 rank).
const RANK_COL: usize = 21;

/// The length the `why` column accepts.
const MAX_WHY: usize = 200;

fn list_of(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

fn to_json(list: &[String]) -> String {
    serde_json::to_string(list).unwrap_or_else(|_| "[]".into())
}

fn from_row(r: &Row<'_>) -> rusqlite::Result<Memory> {
    let kind: String = r.get(2)?;
    let staleness: String = r.get(6)?;
    let (trust, verify): (String, String) = (r.get(14)?, r.get(15)?);
    let created_at: i64 = r.get(10)?;
    Ok(Memory {
        id: r.get(0)?,
        content: r.get(1)?,
        kind: MemoryType::parse(&kind).unwrap_or(MemoryType::Fact),
        confidence: r.get::<_, f64>(3)? as f32,
        sources: list_of(&r.get::<_, String>(4)?),
        supersedes: r.get(5)?,
        staleness: Staleness::parse(&staleness).unwrap_or(Staleness::Fresh),
        sot_tags: list_of(&r.get::<_, String>(7)?),
        symbols: list_of(&r.get::<_, String>(8)?),
        origin: r.get(9)?,
        created_at,
        updated_at: r.get(11)?,
        compiled_at: r.get(12)?,
        deleted_at: r.get(13)?,
        trust: Trust::parse(&trust).unwrap_or_default(),
        verify: VerifyState::parse(&verify).unwrap_or_default(),
        valid_from: r.get::<_, Option<i64>>(16)?.unwrap_or(created_at),
        valid_to: r.get(17)?,
        why: r.get(18)?,
        norm_sha: r.get(19)?,
        file_sha: r.get(20)?,
    })
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

/// Content that fits the 200-character column and says something.
pub fn check_content(content: &str) -> std::result::Result<(), String> {
    let n = content.chars().count();
    if content.trim().is_empty() {
        Err("a memory cannot be empty".into())
    } else if n > MAX_CONTENT {
        Err(format!("a memory is at most {MAX_CONTENT} characters; this one has {n}"))
    } else {
        Ok(())
    }
}

/// A reason that fits the `why` column and says something.
pub(super) fn check_why(why: &str) -> std::result::Result<(), String> {
    let n = why.chars().count();
    if why.trim().is_empty() {
        Err("a why cannot be empty".into())
    } else if n > MAX_WHY {
        Err(format!("a why is at most {MAX_WHY} characters; this one has {n}"))
    } else {
        Ok(())
    }
}

fn get_in(c: &Connection, id: &str) -> rusqlite::Result<Option<Memory>> {
    c.query_row(&format!("SELECT {COLS} FROM memories m WHERE m.id = ?1"), [id], from_row)
        .optional()
}

fn need(c: &Connection, id: &str) -> teff_store::Result<Memory> {
    get_in(c, id)?.ok_or_else(|| StoreError::NotFound(id.to_string()))
}

/// Inserts `n` (already checked and stamped) inside the caller's write transaction.
pub(super) fn insert_in(tx: &rusqlite::Transaction, n: &NewMemory) -> teff_store::Result<Memory> {
    let now = now_ms();
    let taken = match &n.id {
        Some(id) => get_in(tx, id)?.is_some(),
        None => false,
    };
    let id = n.id.clone().filter(|_| !taken).unwrap_or_else(new_id);
    if let Some(old) = &n.supersedes {
        need(tx, old)?;
    }
    tx.execute(
        "INSERT INTO memories (id, content, type, confidence, sources, supersedes, staleness,
           sot_tags, symbols, origin, created_at, updated_at, compiled_at, trust, verify, valid_from,
           why, norm_sha, file_sha)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, ?12, ?13, ?14, ?11, ?15, ?16, ?17)",
        params![
            id,
            n.content,
            n.kind.as_str(),
            f64::from(n.confidence),
            to_json(&n.sources),
            n.supersedes,
            n.staleness.as_str(),
            to_json(&n.sot_tags),
            to_json(&n.symbols),
            n.origin,
            n.created_at.unwrap_or(now),
            n.compiled.then_some(now),
            n.trust.as_str(),
            n.verify.as_str(),
            n.why,
            norm_sha(&n.content),
            n.file_sha,
        ],
    )?;
    ledger::record(tx, &id, "insert", n.writer, &n.content, &n.sources, n.why.as_deref())?;
    if let Some(old) = &n.supersedes {
        // The old row closes where the new one opens; nothing is deleted.
        tx.execute(
            "UPDATE memories SET valid_to = ?1, staleness = 'stale', updated_at = ?2 WHERE id = ?3",
            params![n.created_at.unwrap_or(now), now, old],
        )?;
    }
    need(tx, &id)
}

/// Entries written and not yet taken, oldest first: `(id, kind)`.
type Written = Arc<Mutex<Vec<(String, String)>>>;
type Queues = Mutex<HashMap<usize, (Weak<Db>, Written)>>;

// [SOT:mem:written-queue] Stores over one database share one queue, so the engine's store sees every store's writes.
fn written_queue(db: &Arc<Db>) -> Written {
    static QUEUES: LazyLock<Queues> = LazyLock::new(Default::default);
    let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
    queues.retain(|_, (db, _)| db.strong_count() > 0);
    queues.entry(Arc::as_ptr(db) as usize).or_insert_with(|| (Arc::downgrade(db), Written::default())).1.clone()
}

/// What a successful `insert` or `add_agent` tells the notifier: the memory id and kind, and the session its first `session:turn` source names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryWritten {
    pub id: String,
    pub kind: String,
    pub session: Option<String>,
}

type Notifier = Arc<dyn Fn(MemoryWritten) + Send + Sync>;

/// The session part of the first `session:turn` source.
fn session_of(sources: &[String]) -> Option<String> {
    sources.iter().find_map(|s| match super::verify::parse(s) {
        super::verify::Cite::Turn { session, .. } => Some(session),
        _ => None,
    })
}

pub struct MemoryStore {
    db: Arc<Db>,
    notifier: Mutex<Option<Notifier>>,
    root: Option<PathBuf>,
    pub(super) last_written: std::sync::Mutex<Option<String>>,
    pub(super) written: Written,
}

impl MemoryStore {
    pub fn new(db: Arc<Db>) -> Self {
        let written = written_queue(&db);
        MemoryStore { db, notifier: Mutex::default(), root: None, last_written: std::sync::Mutex::new(None), written }
    }

    // [SOT:hooks:memory-write] The notifier called after each successful `insert` and `add_agent`.
    pub fn set_notifier(&self, notifier: Arc<dyn Fn(MemoryWritten) + Send + Sync>) {
        *self.notifier.lock().unwrap_or_else(PoisonError::into_inner) = Some(notifier);
    }

    fn notifier(&self) -> Option<Notifier> {
        self.notifier.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The project root cited `file:line` sources are read under; the working folder without one.
    pub fn with_root(mut self, root: PathBuf) -> Self {
        self.root = Some(root);
        self
    }

    pub fn root(&self) -> PathBuf {
        self.root.clone().unwrap_or_else(super::verify::default_root)
    }

    pub fn db(&self) -> &Arc<Db> {
        &self.db
    }

    pub fn get(&self, id: &str) -> Result<Option<Memory>> {
        Ok(self.db.read(|c| Ok(get_in(c, id)?))?)
    }

    /// `key` as an exact id, else the one memory whose id starts or ends with it (4 characters
    /// at least); deleted memories are found by an exact id only.
    pub fn resolve(&self, key: &str) -> Result<Memory> {
        let key = key.trim();
        if let Some(m) = self.get(key)? {
            return Ok(m);
        }
        if key.chars().count() < 4 {
            return Err(MemoryError::NotFound(key.to_string()));
        }
        let found = self.db.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLS} FROM memories m WHERE m.deleted_at IS NULL
                 AND (m.id LIKE ?1 ESCAPE '\\' OR m.id LIKE ?2 ESCAPE '\\') ORDER BY m.id"
            ))?;
            let key = key.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            let rows = stmt
                .query_map([format!("{key}%"), format!("%{key}")], from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        match found.len() {
            0 => Err(MemoryError::NotFound(key.to_string())),
            1 => Ok(found.into_iter().next().expect("one")),
            _ => Err(MemoryError::Ambiguous(
                key.to_string(),
                found.iter().map(|m| m.short_id().to_string()).collect::<Vec<_>>().join(", "),
            )),
        }
    }

    pub fn list(&self, f: &Filter) -> Result<Vec<Memory>> {
        Ok(self.db.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLS} FROM memories m
                 WHERE (?1 IS NULL OR m.type = ?1) AND (?2 IS NULL OR m.staleness = ?2)
                   AND (?3 OR m.deleted_at IS NULL)
                   AND (?4 IS NULL OR EXISTS (SELECT 1 FROM json_each(m.sot_tags) WHERE value = ?4))
                 ORDER BY m.created_at DESC, m.id DESC"
            ))?;
            let rows = stmt
                .query_map(
                    params![
                        f.kind.map(MemoryType::as_str),
                        f.staleness.map(Staleness::as_str),
                        f.include_deleted,
                        f.tag
                    ],
                    from_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?)
    }

    // [SOT:store:prompts-names] Prompt SQL reads `prompts` and `prompts_fts`; recall ids and kinds keep their `dec:` and `decision` names.
    /// FTS5 BM25 over memories and decisions. `sot:KEY` words filter by tag; the other words
    /// are the query. Only tags: the newest tagged items.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
        self.db.flush()?;
        let (mut tags, mut words) = (Vec::<String>::new(), Vec::<&str>::new());
        for word in query.split_whitespace() {
            match word.strip_prefix("sot:").filter(|k| !k.is_empty()) {
                Some(key) => tags.push(key.to_string()),
                None => words.push(word),
            }
        }
        tags.sort();
        tags.dedup();
        let fts = fts_query(&words.join(" "));
        let want = serde_json::to_string(&tags).unwrap_or_else(|_| "[]".into());
        let need_tags = tags.len() as i64;
        let limit = limit as i64;
        Ok(self.db.read(|c| {
            let mut hits = Vec::new();
            let tagged = |col: &str| {
                format!(
                    "(?3 = 0 OR (SELECT count(DISTINCT value) FROM json_each({col})
                       WHERE value IN (SELECT value FROM json_each(?2))) = ?3)"
                )
            };
            let (memory_sql, decision_sql) = match &fts {
                Some(_) => (
                    format!(
                        "SELECT {COLS}, bm25(memories_fts) FROM memories_fts f JOIN memories m ON m.rowid = f.rowid
                         WHERE memories_fts MATCH ?1 AND m.deleted_at IS NULL AND {}
                         ORDER BY bm25(memories_fts) LIMIT ?4",
                        tagged("m.sot_tags")
                    ),
                    format!(
                        "SELECT d.id, d.input, d.sot_tags, bm25(prompts_fts) FROM prompts_fts f JOIN prompts d ON d.rowid = f.rowid
                         WHERE prompts_fts MATCH ?1 AND {}
                         ORDER BY bm25(prompts_fts) LIMIT ?4",
                        tagged("d.sot_tags")
                    ),
                ),
                None => (
                    format!(
                        "SELECT {COLS}, 0.0 FROM memories m WHERE ?1 IS NOT NULL AND m.deleted_at IS NULL AND {}
                         ORDER BY m.created_at DESC, m.id DESC LIMIT ?4",
                        tagged("m.sot_tags")
                    ),
                    format!(
                        "SELECT d.id, d.input, d.sot_tags, 0.0 FROM prompts d WHERE ?1 IS NOT NULL AND {}
                         ORDER BY d.created_at DESC, d.id DESC LIMIT ?4",
                        tagged("d.sot_tags")
                    ),
                ),
            };
            if fts.is_none() && tags.is_empty() {
                return Ok(hits);
            }
            let q = fts.clone().unwrap_or_else(|| "tags".to_string());
            let mut stmt = c.prepare(&memory_sql)?;
            let rows = stmt.query_map(params![q, want, need_tags, limit], |r| {
                Ok((from_row(r)?, r.get::<_, f64>(RANK_COL)?))
            })?;
            for row in rows {
                let (m, rank) = row?;
                hits.push(Hit { kind: HitKind::Memory, id: m.id, text: m.content, tags: m.sot_tags, rank });
            }
            let mut stmt = c.prepare(&decision_sql)?;
            let rows = stmt.query_map(params![q, want, need_tags, limit], |r| {
                Ok(Hit {
                    kind: HitKind::Decision,
                    id: r.get(0)?,
                    text: r.get(1)?,
                    tags: list_of(&r.get::<_, String>(2)?),
                    rank: r.get(3)?,
                })
            })?;
            for row in rows {
                hits.push(row?);
            }
            hits.sort_by(|a, b| a.rank.total_cmp(&b.rank));
            hits.truncate(limit as usize);
            Ok(hits)
        })?)
    }

    /// Fresh, undeleted memories matching the keywords of `text`, best BM25 first.
    pub fn candidates(&self, text: &str, limit: usize) -> Result<Vec<Memory>> {
        let Some(q) = fts_query(text) else {
            return Ok(Vec::new());
        };
        Ok(self.db.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {COLS} FROM memories_fts f JOIN memories m ON m.rowid = f.rowid
                 WHERE memories_fts MATCH ?1 AND m.staleness = 'fresh' AND m.deleted_at IS NULL
                 ORDER BY bm25(memories_fts), m.id LIMIT ?2"
            ))?;
            let rows = stmt
                .query_map(params![q, limit as i64], from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?)
    }

    /// Checks `n` and stamps its cited sources and file hash; the copy `insert_in` writes.
    pub(super) fn prepared(&self, n: &NewMemory) -> Result<NewMemory> {
        check_content(&n.content).map_err(StoreError::Invalid)?;
        if let Some(why) = &n.why {
            check_why(why).map_err(StoreError::Invalid)?;
        }
        let mut n = n.clone();
        // A cited `file:line` keeps the hash of that line as it is now.
        let root = self.root();
        super::verify::stamp(&root, &mut n.sources);
        if n.file_sha.is_none() {
            let cited = n.sources.iter().find_map(|s| super::verify::cited_path(s));
            n.file_sha = cited.and_then(|path| super::verify::read_cited(&root, &path)).map(|bytes| sha256_hex(&bytes));
        }
        // Before the insert, so the recall trigger finds the rows.
        if !n.symbols.is_empty() {
            let folder = self.db.path().parent().unwrap_or(std::path::Path::new("."));
            let code = crate::index::open_code(&teff_store::StorePaths::at(folder))?;
            super::cite::record(&self.db, &code.db, &n.symbols)?;
        }
        Ok(n)
    }

    pub fn insert(&self, n: &NewMemory) -> Result<Memory> {
        let n = self.prepared(n)?;
        let symbols = n.symbols.clone();
        let made = self.db.write(move |tx| insert_in(tx, &n))?;
        // The row is written; a code store that cannot be opened only leaves it unpinned.
        if !symbols.is_empty()
            && let Some(folder) = self.db.path().parent()
            && let Ok(code) = crate::index::open_code(&teff_store::StorePaths::at(folder))
        {
            super::stale::pin(&self.db, &code.db, &self.root(), &made.id, &symbols);
        }
        // A notified write is not queued as well, so `memory_write` fires once.
        match self.notifier() {
            Some(notify) => notify(MemoryWritten { id: made.id.clone(), kind: made.kind.as_str().to_string(), session: session_of(&made.sources) }),
            None => self.queue_written(&made.id, made.kind.as_str()),
        }
        Ok(made)
    }

    /// Queues one written entry for `take_written`.
    pub(super) fn queue_written(&self, id: &str, kind: &str) {
        self.written.lock().unwrap_or_else(PoisonError::into_inner).push((id.to_string(), kind.to_string()));
    }

    /// Fills `norm_sha` of every live row that lacks it; the count of rows filled.
    pub fn backfill_norm_sha(&self) -> Result<usize> {
        Ok(self.db.write(|tx| {
            let rows = tx
                .prepare("SELECT id, content FROM memories WHERE norm_sha IS NULL AND deleted_at IS NULL")?
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, content) in &rows {
                tx.execute("UPDATE memories SET norm_sha = ?1 WHERE id = ?2", params![norm_sha(content), id])?;
            }
            Ok(rows.len())
        })?)
    }

    pub fn link(&self, source: &str, target: &str, kind: LinkKind) -> Result<()> {
        let (s, t) = (source.to_string(), target.to_string());
        Ok(self.db.write(move |tx| {
            tx.execute(
                "INSERT OR IGNORE INTO memory_links (source_id, target_id, kind, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![s, t, kind.as_str(), now_ms()],
            )?;
            Ok(())
        })?)
    }

    /// Links `memory` points at and links pointing at it.
    pub fn links(&self, id: &str) -> Result<Vec<Link>> {
        Ok(self.db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT source_id, target_id, kind FROM memory_links
                 WHERE source_id = ?1 OR target_id = ?1 ORDER BY created_at, kind, source_id",
            )?;
            let rows = stmt
                .query_map([id], |r| {
                    let kind: String = r.get(2)?;
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, kind))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(source, target, kind)| Some(Link { source, target, kind: LinkKind::parse(&kind)? }))
                .collect())
        })?)
    }

    pub fn set_staleness(&self, id: &str, staleness: Staleness) -> Result<()> {
        let id = id.to_string();
        Ok(self.db.write(move |tx| {
            need(tx, &id)?;
            let now = now_ms();
            // A memory that goes stale stops holding now, unless a supersede already closed it.
            tx.execute(
                "UPDATE memories SET staleness = ?1, updated_at = ?2,
                   valid_to = CASE WHEN ?1 = 'stale' THEN COALESCE(valid_to, ?2) ELSE valid_to END
                 WHERE id = ?3",
                params![staleness.as_str(), now, id],
            )?;
            Ok(())
        })?)
    }

    /// Writes the verify state of `id`; the update trigger carries it to the recall row.
    pub fn set_verify(&self, id: &str, verify: VerifyState) -> Result<()> {
        let id = id.to_string();
        Ok(self.db.write(move |tx| {
            need(tx, &id)?;
            tx.execute("UPDATE memories SET verify = ?1 WHERE id = ?2", params![verify.as_str(), id])?;
            Ok(())
        })?)
    }

    /// The user accepts a memory: an imported one gets `user` trust, a refused one a ledger row; false when it was neither.
    pub fn accept(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        Ok(self.db.write(move |tx| {
            let m = need(tx, &id)?;
            let changed = tx.execute(
                "UPDATE memories SET trust = 'user', updated_at = ?1 WHERE id = ?2 AND trust = 'imported'",
                params![now_ms(), id],
            )?;
            let refused = ledger::known_in(tx, &id)? != Some(Known::Yes);
            if refused {
                ledger::record(tx, &id, "update", Writer::User, &m.content, &[], None)?;
            }
            Ok(changed > 0 || refused)
        })?)
    }

    /// Adds `sources` to `id` and keeps the larger confidence: the same fact seen again.
    pub fn absorb(&self, id: &str, sources: &[String], confidence: f32) -> Result<()> {
        let (id, mut sources) = (id.to_string(), sources.to_vec());
        super::verify::stamp(&self.root(), &mut sources);
        Ok(self.db.write(move |tx| {
            let m = need(tx, &id)?;
            let mut all = m.sources.clone();
            for s in sources {
                if !all.contains(&s) {
                    all.push(s);
                }
            }
            tx.execute(
                "UPDATE memories SET sources = ?1, confidence = ?2, updated_at = ?3, compiled_at = ?3 WHERE id = ?4",
                params![to_json(&all), f64::from(m.confidence.max(confidence)), now_ms(), id],
            )?;
            Ok(())
        })?)
    }

    /// `drop` folds into `keep`: sources joined, the larger confidence, a `merged` link, `drop`
    /// archived.
    pub fn merge(&self, keep: &str, drop: &str) -> Result<()> {
        if keep == drop {
            return Err(invalid("a memory cannot merge into itself").into());
        }
        let (keep, drop) = (keep.to_string(), drop.to_string());
        Ok(self.db.write(move |tx| {
            let (a, b) = (need(tx, &keep)?, need(tx, &drop)?);
            let mut sources = a.sources.clone();
            for s in &b.sources {
                if !sources.contains(s) {
                    sources.push(s.clone());
                }
            }
            let now = now_ms();
            tx.execute(
                "UPDATE memories SET sources = ?1, confidence = ?2, updated_at = ?3 WHERE id = ?4",
                params![to_json(&sources), f64::from(a.confidence.max(b.confidence)), now, keep],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO memory_links (source_id, target_id, kind, created_at) VALUES (?1, ?2, 'merged', ?3)",
                params![keep, drop, now],
            )?;
            tx.execute(
                "UPDATE memories SET staleness = 'archived', updated_at = ?1 WHERE id = ?2",
                params![now, drop],
            )?;
            Ok(())
        })?)
    }

    pub fn rename(&self, id: &str, content: &str) -> Result<()> {
        check_content(content).map_err(StoreError::Invalid)?;
        let (id, content) = (id.to_string(), content.to_string());
        Ok(self.db.write(move |tx| {
            need(tx, &id)?;
            tx.execute(
                "UPDATE memories SET content = ?1, norm_sha = ?2, updated_at = ?3 WHERE id = ?4",
                params![content, norm_sha(&content), now_ms(), id],
            )?;
            ledger::record(tx, &id, "update", Writer::User, &content, &[], None)?;
            Ok(())
        })?)
    }

    /// Hides the memory, or with `purge` removes the row and its links.
    pub fn delete(&self, id: &str, purge: bool) -> Result<()> {
        let id = id.to_string();
        Ok(self.db.write(move |tx| {
            need(tx, &id)?;
            if purge {
                tx.execute("UPDATE memories SET supersedes = NULL WHERE supersedes = ?1", [&id])?;
                tx.execute("DELETE FROM memories WHERE id = ?1", [&id])?;
            } else {
                tx.execute(
                    "UPDATE memories SET deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
                    params![now_ms(), id],
                )?;
            }
            Ok(())
        })?)
    }

    /// An agent memory for `role`; false when the same content is already stored for it.
    pub fn add_agent(&self, role: Role, content: &str, kind: MemoryType, sources: &[String]) -> Result<bool> {
        check_content(content).map_err(StoreError::Invalid)?;
        let session = session_of(sources);
        let (role, content, sources) = (enum_str(&role), content.to_string(), sources.to_vec());
        let id = new_id();
        let row_id = id.clone();
        let added = self.db.write(move |tx| {
            let have: i64 = tx.query_row(
                "SELECT count(*) FROM agent_memory WHERE role = ?1 AND content = ?2",
                params![role, content],
                |r| r.get(0),
            )?;
            if have > 0 {
                return Ok(false);
            }
            let now = now_ms();
            tx.execute(
                "INSERT INTO agent_memory (id, role, content, type, sources, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![row_id, role, content, kind.as_str(), to_json(&sources), now],
            )?;
            Ok(true)
        })?;
        if added && let Some(notify) = self.notifier() {
            notify(MemoryWritten { id, kind: kind.as_str().to_string(), session });
        }
        Ok(added)
    }

    pub fn agent_memories(&self, role: Role) -> Result<Vec<AgentMemory>> {
        let role = enum_str(&role);
        Ok(self.db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT id, role, content, type, sources, created_at, updated_at FROM agent_memory
                 WHERE role = ?1 ORDER BY created_at, id",
            )?;
            let rows = stmt
                .query_map([role], |r| {
                    Ok(AgentMemory {
                        id: r.get(0)?,
                        role: r.get(1)?,
                        content: r.get(2)?,
                        kind: r.get(3)?,
                        sources: list_of(&r.get::<_, String>(4)?),
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?)
    }

    pub fn clear_agent(&self, role: Role) -> Result<usize> {
        let role = enum_str(&role);
        Ok(self.db.write(move |tx| Ok(tx.execute("DELETE FROM agent_memory WHERE role = ?1", [role])?))?)
    }

    /// The marks of the last finished run; nothing yet when none ran.
    pub fn last_run(&self) -> Result<RunMark> {
        Ok(self.db.read(|c| {
            Ok(c.query_row(
                "SELECT through_decision, through_summary_at FROM compile_runs
                 WHERE finished_at IS NOT NULL ORDER BY started_at DESC, id DESC LIMIT 1",
                [],
                |r| Ok(RunMark { through_decision: r.get(0)?, through_summary_at: r.get(1)? }),
            )
            .optional()?
            .unwrap_or_default())
        })?)
    }

    pub fn record_run(&self, run: &RunRecord) -> Result<()> {
        let run = run.clone();
        Ok(self.db.write(move |tx| {
            tx.execute(
                "INSERT INTO compile_runs (id, started_at, finished_at, through_decision, through_summary_at,
                   created, merged, superseded, report) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    new_id(),
                    run.started_at,
                    now_ms(),
                    run.mark.through_decision,
                    run.mark.through_summary_at,
                    run.created as i64,
                    run.merged as i64,
                    run.superseded as i64,
                    run.report
                ],
            )?;
            Ok(())
        })?)
    }

    /// Summaries of failed turns that touched any of `paths` (a path ending in `/` names a folder).
    pub fn failures(&self, paths: &[String]) -> Result<Vec<String>> {
        let filter = super::failures::FailureFilter {
            now_ms: now_ms(),
            days: 30,
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            paths: paths.to_vec(),
        };
        let mut lines: Vec<String> = super::failures::failures_view(&self.db, &filter)?
            .into_iter()
            .map(|r| format!("{} {}: {}", r.tool, r.path, r.error))
            .collect();
        self.db.flush()?;
        let wanted = serde_json::json!(paths).to_string();
        let old = self.db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT s.summary FROM turn_summaries s
                 JOIN turn_facts f ON f.session_id = s.session_id AND f.turn = s.turn,
                 json_each(f.paths) p, json_each(?1) wanted
                 WHERE s.status = 'FAILURE'
                   AND (p.value = wanted.value
                        OR (substr(wanted.value, -1) = '/' AND substr(p.value, 1, length(wanted.value)) = wanted.value))",
            )?;
            let rows = stmt.query_map([wanted], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(rows)
        })?;
        for line in old {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        Ok(lines)
    }

    /// A decision's prompt and understanding.
    pub fn decision(&self, id: &str) -> Result<Option<(String, Option<String>)>> {
        self.db.flush()?;
        Ok(self.db.read(|c| {
            Ok(c.query_row("SELECT input, understanding FROM prompts WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?)
        })?)
    }

    /// A turn summary's status and text.
    pub fn summary(&self, session: &str, turn: u32) -> Result<Option<(String, String)>> {
        self.db.flush()?;
        Ok(self.db.read(|c| {
            Ok(c.query_row(
                "SELECT status, summary FROM turn_summaries WHERE session_id = ?1 AND turn = ?2",
                params![session, turn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?)
    }
}
