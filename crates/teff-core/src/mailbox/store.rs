//! SQL for `agent_messages`: inserts, answers, settles and reads.

use rusqlite::types::{Type, Value};
use rusqlite::{Row, params, params_from_iter};
use teff_store::{Db, Result};

use super::{Addr, Message};
use crate::protocol::{AgentId, DecidedBy, Decision, MessageKind, MessageStatus, SessionId, TaskId};

const COLS: &str = "id, session_id, from_agent, to_agent, kind, task_id, subject, body, detail, blocking, status, \
                    decision, answer, decided_by, default_applied, created_ms, due_ms, answered_ms";

/// A cleaned message ready to store.
pub(super) struct Fresh {
    pub session: String,
    pub from: String,
    pub to: String,
    pub kind: MessageKind,
    pub task: Option<String>,
    pub subject: String,
    pub body: String,
    pub detail: Option<String>,
    pub blocking: bool,
    pub due_ms: Option<i64>,
    pub now: i64,
    /// Stored already answered by the orchestrator: a record nothing waits on.
    pub record: bool,
    /// The per-agent cap checked in the same transaction; `None` skips it.
    pub cap: Option<u32>,
}

// [SOT:mail:store] The insert, answer, settle and cancel statements on agent_messages; each is one transaction.
pub(super) fn insert(db: &Db, f: Fresh) -> Result<std::result::Result<i64, u32>> {
    db.write(move |tx| {
        if let Some(limit) = f.cap {
            let posted: i64 = tx.query_row(
                "SELECT count(*) FROM agent_messages WHERE session_id = ?1 AND from_agent = ?2",
                params![f.session, f.from],
                |r| r.get(0),
            )?;
            if posted >= i64::from(limit) {
                return Ok(Err(limit));
            }
        }
        let (status, decided_by, answered) = if f.record { ("answered", Some("orchestrator"), Some(f.now)) } else { ("open", None, None) };
        tx.execute(
            "INSERT INTO agent_messages (session_id, from_agent, to_agent, kind, task_id, subject, body, detail, \
             blocking, status, decided_by, created_ms, due_ms, answered_ms) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                f.session,
                f.from,
                f.to,
                f.kind.as_str(),
                f.task,
                f.subject,
                f.body,
                f.detail,
                i64::from(f.blocking),
                status,
                decided_by,
                f.now,
                f.due_ms,
                answered
            ],
        )?;
        Ok(Ok(tx.last_insert_rowid()))
    })
}

/// True when this call settled the row; false when it was no longer open.
pub(super) fn answer(db: &Db, id: i64, decision: Decision, text: Option<String>, by: DecidedBy, now: i64) -> Result<bool> {
    db.write(move |tx| {
        let changed = tx.execute(
            "UPDATE agent_messages SET status = 'answered', decision = ?2, answer = ?3, decided_by = ?4, answered_ms = ?5 \
             WHERE id = ?1 AND status = 'open'",
            params![id, decision.as_str(), text, by.as_str(), now],
        )?;
        Ok(changed == 1)
    })
}

/// Expires an open row with the default recorded; false when it was no longer open.
pub(super) fn settle_default(db: &Db, id: i64, decision: Option<Decision>, text: Option<String>, now: i64) -> Result<bool> {
    db.write(move |tx| {
        let changed = tx.execute(
            "UPDATE agent_messages SET status = 'expired', decision = ?2, answer = ?3, decided_by = 'default', \
             default_applied = 1, answered_ms = ?4 WHERE id = ?1 AND status = 'open'",
            params![id, decision.map(Decision::as_str), text, now],
        )?;
        Ok(changed == 1)
    })
}

pub(super) fn cancel(db: &Db, id: i64, now: i64) -> Result<bool> {
    db.write(move |tx| {
        let changed = tx.execute(
            "UPDATE agent_messages SET status = 'cancelled', answered_ms = ?2 WHERE id = ?1 AND status = 'open'",
            params![id, now],
        )?;
        Ok(changed == 1)
    })
}

/// Cancels every open row from or to the agent in the session of its newest row and returns their ids.
pub(super) fn cancel_agent(db: &Db, agent: &str, now: i64) -> Result<Vec<i64>> {
    let agent = agent.to_string();
    db.write(move |tx| {
        let ids = {
            let mut stmt = tx.prepare(
                "SELECT id FROM agent_messages WHERE status = 'open' AND (from_agent = ?1 OR to_agent = ?1) AND session_id = \n                 (SELECT session_id FROM agent_messages WHERE from_agent = ?1 OR to_agent = ?1 ORDER BY id DESC LIMIT 1)",
            )?;
            stmt.query_map([&agent], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in &ids {
            tx.execute("UPDATE agent_messages SET status = 'cancelled', answered_ms = ?2 WHERE id = ?1", params![id, now])?;
        }
        Ok(ids)
    })
}

pub(super) fn get(db: &Db, id: i64) -> Result<Option<Message>> {
    Ok(select(db, "WHERE id = ?1", vec![Value::Integer(id)])?.into_iter().next())
}

/// Rows matching the tail of a `SELECT`, in the order the tail gives.
pub(super) fn select(db: &Db, tail: &'static str, args: Vec<Value>) -> Result<Vec<Message>> {
    db.read(move |c| {
        let mut stmt = c.prepare(&format!("SELECT {COLS} FROM agent_messages {tail}"))?;
        let rows = stmt.query_map(params_from_iter(args), map)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn map(r: &Row) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        session: SessionId(r.get(1)?),
        from: AgentId(r.get(2)?),
        to: Addr::parse(&r.get::<_, String>(3)?),
        kind: required(r, 4, MessageKind::parse)?,
        task: r.get::<_, Option<String>>(5)?.map(TaskId),
        subject: r.get(6)?,
        body: r.get(7)?,
        detail: r.get(8)?,
        blocking: r.get::<_, i64>(9)? != 0,
        status: required(r, 10, MessageStatus::parse)?,
        decision: parsed(r, 11, Decision::parse)?,
        answer: r.get(12)?,
        decided_by: parsed(r, 13, DecidedBy::parse)?,
        default_applied: r.get::<_, i64>(14)? != 0,
        created_ms: r.get(15)?,
        due_ms: r.get(16)?,
        answered_ms: r.get(17)?,
    })
}

/// `None` for a NULL column; an unknown name is a conversion error.
fn parsed<T>(r: &Row, idx: usize, parse: fn(&str) -> Option<T>) -> rusqlite::Result<Option<T>> {
    let Some(text) = r.get::<_, Option<String>>(idx)? else { return Ok(None) };
    match parse(&text) {
        Some(v) => Ok(Some(v)),
        None => Err(rusqlite::Error::FromSqlConversionFailure(idx, Type::Text, format!("unknown value `{text}`").into())),
    }
}

fn required<T>(r: &Row, idx: usize, parse: fn(&str) -> Option<T>) -> rusqlite::Result<T> {
    parsed(r, idx, parse)?.ok_or(rusqlite::Error::InvalidColumnType(idx, "enum".into(), Type::Null))
}
