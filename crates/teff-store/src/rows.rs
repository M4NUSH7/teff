//! Row structs and one plain insert and one query per core table. Anything richer is SQL
//! written by the caller. JSON columns are carried as text.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::error::Result;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub agent_name: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub title: Option<String>,
    pub mode: String,
    pub output_style: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub ended_at: Option<i64>,
    /// The session this one took over from (`/handoff-next`), and the handoff document.
    pub handoff_from: Option<String>,
    pub handoff_doc: Option<String>,
}

pub fn insert_session(c: &Connection, s: &Session) -> Result<()> {
    c.execute(
        "INSERT INTO sessions (id, parent_id, role, agent_name, provider, model, title, mode,
           output_style, created_at, updated_at, ended_at, handoff_from, handoff_doc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            s.id,
            s.parent_id,
            s.role,
            s.agent_name,
            s.provider,
            s.model,
            s.title,
            s.mode,
            s.output_style,
            s.created_at,
            s.updated_at,
            s.ended_at,
            s.handoff_from,
            s.handoff_doc
        ],
    )?;
    Ok(())
}

pub fn session(c: &Connection, id: &str) -> Result<Option<Session>> {
    Ok(c.query_row(
        "SELECT id, parent_id, role, agent_name, provider, model, title, mode, output_style,
           created_at, updated_at, ended_at, handoff_from, handoff_doc FROM sessions WHERE id = ?1",
        [id],
        |r| {
            Ok(Session {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                role: r.get(2)?,
                agent_name: r.get(3)?,
                provider: r.get(4)?,
                model: r.get(5)?,
                title: r.get(6)?,
                mode: r.get(7)?,
                output_style: r.get(8)?,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
                ended_at: r.get(11)?,
                handoff_from: r.get(12)?,
                handoff_doc: r.get(13)?,
            })
        },
    )
    .optional()?)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub turn: i64,
    pub seq: i64,
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub content: Option<String>,
    /// JSON; thinking blocks are stored opaque.
    pub blocks: Option<String>,
    pub tokens: Option<i64>,
    pub created_at: i64,
}

// [SOT:store:message-origin] A message the harness wrote for the model is marked after it is stored.
pub fn set_harness_origin(c: &Connection, session_id: &str, turn: i64, seq: i64) -> Result<()> {
    c.execute(
        "UPDATE messages SET origin = 'harness' WHERE session_id = ?1 AND turn = ?2 AND seq = ?3",
        params![session_id, turn, seq],
    )?;
    Ok(())
}

/// The ids of the messages of `session_id` that the harness wrote.
pub fn harness_messages(c: &Connection, session_id: &str) -> Result<Vec<String>> {
    let mut stmt = c.prepare("SELECT id FROM messages WHERE session_id = ?1 AND origin = 'harness' ORDER BY turn, seq")?;
    let rows = stmt.query_map(params![session_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
}

pub fn insert_message(c: &Connection, m: &Message) -> Result<()> {
    c.execute(
        "INSERT INTO messages (id, session_id, turn, seq, role, content, blocks, tokens, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![m.id, m.session_id, m.turn, m.seq, m.role, m.content, m.blocks, m.tokens, m.created_at],
    )?;
    Ok(())
}

/// A session's messages in turn and sequence order.
pub fn messages(c: &Connection, session_id: &str) -> Result<Vec<Message>> {
    query(
        c,
        "SELECT id, session_id, turn, seq, role, content, blocks, tokens, created_at
         FROM messages WHERE session_id = ?1 ORDER BY turn, seq",
        session_id,
        |r| {
            Ok(Message {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn: r.get(2)?,
                seq: r.get(3)?,
                role: r.get(4)?,
                content: r.get(5)?,
                blocks: r.get(6)?,
                tokens: r.get(7)?,
                created_at: r.get(8)?,
            })
        },
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub session_id: String,
    pub message_id: Option<String>,
    pub turn: i64,
    pub tool: String,
    /// MCP server, when the tool came from one.
    pub server: Option<String>,
    /// JSON.
    pub input: String,
    pub output: Option<String>,
    pub blob: Option<String>,
    pub status: String,
    /// `allow_once`, `allow_always`, `deny`, `rule` or `mode`.
    pub approval: Option<String>,
    pub exit_code: Option<i64>,
    pub duration_ms: Option<i64>,
    pub created_at: i64,
}

pub fn insert_tool_call(c: &Connection, t: &ToolCall) -> Result<()> {
    c.execute(
        "INSERT INTO tool_calls (id, session_id, message_id, turn, tool, server, input, output,
           blob, status, approval, exit_code, duration_ms, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            t.id,
            t.session_id,
            t.message_id,
            t.turn,
            t.tool,
            t.server,
            t.input,
            t.output,
            t.blob,
            t.status,
            t.approval,
            t.exit_code,
            t.duration_ms,
            t.created_at
        ],
    )?;
    Ok(())
}

/// A session's tool calls in turn and creation order.
pub fn tool_calls(c: &Connection, session_id: &str) -> Result<Vec<ToolCall>> {
    query(
        c,
        "SELECT id, session_id, message_id, turn, tool, server, input, output, blob, status,
           approval, exit_code, duration_ms, created_at
         FROM tool_calls WHERE session_id = ?1 ORDER BY turn, created_at, id",
        session_id,
        |r| {
            Ok(ToolCall {
                id: r.get(0)?,
                session_id: r.get(1)?,
                message_id: r.get(2)?,
                turn: r.get(3)?,
                tool: r.get(4)?,
                server: r.get(5)?,
                input: r.get(6)?,
                output: r.get(7)?,
                blob: r.get(8)?,
                status: r.get(9)?,
                approval: r.get(10)?,
                exit_code: r.get(11)?,
                duration_ms: r.get(12)?,
                created_at: r.get(13)?,
            })
        },
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub id: String,
    pub session_id: String,
    pub turn: i64,
    pub provider: String,
    pub model_requested: String,
    pub model_served: Option<String>,
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub reasoning: i64,
    pub cost_usd: Option<f64>,
    pub latency_ms: Option<i64>,
    pub created_at: i64,
    /// Why a call with caching on read nothing from the cache (`tools_changed`, `expired`, ...).
    pub cache_miss: Option<String>,
    /// The protocol role string of the agent that made the call; `None` before migration 0013.
    pub agent_type: Option<String>,
    /// `ok`, `failed` or `cancelled`.
    pub outcome: String,
    /// For `failed`: `auth`, `context_too_long`, `bad_request`, `server`, `network`, `decode`, `limit`.
    pub error_kind: Option<String>,
    pub retries: i64,
    pub ttft_ms: Option<i64>,
    /// Not the role's first usable model.
    pub fallback: bool,
    /// What the call would have cost with no cache read or write.
    pub cost_uncached_usd: Option<f64>,
    /// The provider's response id; `None` before migration 0020 or when the wire gives none.
    pub response_id: Option<String>,
    /// False when the wire reported no cache-creation count, so `cache_write` is unknown.
    pub cache_write_known: bool,
}

impl Default for Usage {
    fn default() -> Self {
        Usage {
            id: String::new(),
            session_id: String::new(),
            turn: 0,
            provider: String::new(),
            model_requested: String::new(),
            model_served: None,
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            reasoning: 0,
            cost_usd: None,
            latency_ms: None,
            created_at: 0,
            cache_miss: None,
            agent_type: None,
            outcome: "ok".into(),
            error_kind: None,
            retries: 0,
            ttft_ms: None,
            fallback: false,
            cost_uncached_usd: None,
            response_id: None,
            cache_write_known: true,
        }
    }
}

pub fn insert_usage(c: &Connection, u: &Usage) -> Result<()> {
    c.execute(
        "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, model_served,
           input, output, cache_read, cache_write, reasoning, cost_usd, latency_ms, created_at,
           cache_miss, role, outcome, error_kind, retries, ttft_ms, fallback, cost_uncached_usd,
           response_id, cache_write_known)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
           ?20, ?21, ?22, ?23, ?24)",
        params![
            u.id,
            u.session_id,
            u.turn,
            u.provider,
            u.model_requested,
            u.model_served,
            u.input,
            u.output,
            u.cache_read,
            u.cache_write,
            u.reasoning,
            u.cost_usd,
            u.latency_ms,
            u.created_at,
            u.cache_miss,
            u.agent_type,
            u.outcome,
            u.error_kind,
            u.retries,
            u.ttft_ms,
            u.fallback,
            u.cost_uncached_usd,
            u.response_id,
            u.cache_write_known
        ],
    )?;
    Ok(())
}

/// A session's usage rows in turn and creation order.
pub fn usage(c: &Connection, session_id: &str) -> Result<Vec<Usage>> {
    query(
        c,
        "SELECT id, session_id, turn, provider, model_requested, model_served, input, output,
           cache_read, cache_write, reasoning, cost_usd, latency_ms, created_at, cache_miss,
           role, outcome, error_kind, retries, ttft_ms, fallback, cost_uncached_usd,
           response_id, cache_write_known
         FROM usage_log WHERE session_id = ?1 ORDER BY turn, created_at, id",
        session_id,
        |r| {
            Ok(Usage {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn: r.get(2)?,
                provider: r.get(3)?,
                model_requested: r.get(4)?,
                model_served: r.get(5)?,
                input: r.get(6)?,
                output: r.get(7)?,
                cache_read: r.get(8)?,
                cache_write: r.get(9)?,
                reasoning: r.get(10)?,
                cost_usd: r.get(11)?,
                latency_ms: r.get(12)?,
                created_at: r.get(13)?,
                cache_miss: r.get(14)?,
                agent_type: r.get(15)?,
                outcome: r.get(16)?,
                error_kind: r.get(17)?,
                retries: r.get(18)?,
                ttft_ms: r.get(19)?,
                fallback: r.get(20)?,
                cost_uncached_usd: r.get(21)?,
                response_id: r.get(22)?,
                cache_write_known: r.get(23)?,
            })
        },
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorRow {
    pub id: String,
    pub session_id: Option<String>,
    /// `provider`, `tool`, `hook`, `store` or `internal`.
    pub kind: String,
    pub code: Option<String>,
    pub message: String,
    /// JSON.
    pub context: Option<String>,
    pub created_at: i64,
}

pub fn insert_error(c: &Connection, e: &ErrorRow) -> Result<()> {
    c.execute(
        "INSERT INTO errors (id, session_id, kind, code, message, context, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            e.id,
            e.session_id,
            e.kind,
            e.code,
            e.message,
            e.context,
            e.created_at
        ],
    )?;
    Ok(())
}

/// The most recent errors first, at most `limit`.
pub fn errors(c: &Connection, limit: i64) -> Result<Vec<ErrorRow>> {
    let mut stmt = c.prepare(
        "SELECT id, session_id, kind, code, message, context, created_at
         FROM errors ORDER BY created_at DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit], |r| {
            Ok(ErrorRow {
                id: r.get(0)?,
                session_id: r.get(1)?,
                kind: r.get(2)?,
                code: r.get(3)?,
                message: r.get(4)?,
                context: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub id: String,
    pub session_id: String,
    pub turn: i64,
    /// The verbatim prompt.
    pub input: String,
    /// At most 200 characters; the database rejects longer text.
    pub understanding: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

pub fn insert_decision(c: &Connection, d: &Decision) -> Result<()> {
    c.execute(
        "INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            d.id,
            d.session_id,
            d.turn,
            d.input,
            d.understanding,
            d.created_at,
            d.updated_at
        ],
    )?;
    Ok(())
}

/// A session's decisions in turn order.
pub fn decisions(c: &Connection, session_id: &str) -> Result<Vec<Decision>> {
    query(
        c,
        "SELECT id, session_id, turn, input, understanding, created_at, updated_at
         FROM prompts WHERE session_id = ?1 ORDER BY turn, created_at, id",
        session_id,
        |r| {
            Ok(Decision {
                id: r.get(0)?,
                session_id: r.get(1)?,
                turn: r.get(2)?,
                input: r.get(3)?,
                understanding: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        },
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlobRow {
    pub sha256: String,
    pub bytes: i64,
    pub created_at: i64,
}

/// Normally called through `blobs::put`, which also writes the file.
pub fn insert_blob(c: &Connection, b: &BlobRow) -> Result<()> {
    c.execute(
        "INSERT OR IGNORE INTO blobs (sha256, bytes, created_at) VALUES (?1, ?2, ?3)",
        params![b.sha256, b.bytes, b.created_at],
    )?;
    Ok(())
}

pub fn blob(c: &Connection, sha256: &str) -> Result<Option<BlobRow>> {
    Ok(c.query_row(
        "SELECT sha256, bytes, created_at FROM blobs WHERE sha256 = ?1",
        [sha256],
        |r| {
            Ok(BlobRow {
                sha256: r.get(0)?,
                bytes: r.get(1)?,
                created_at: r.get(2)?,
            })
        },
    )
    .optional()?)
}

fn query<T>(
    c: &Connection,
    sql: &str,
    key: &str,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = c.prepare(sql)?;
    let rows = stmt
        .query_map([key], map)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}
