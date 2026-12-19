//! The links of a helper agent, joined through its own session.

use rusqlite::Connection;
use teff_store::{Db, StoreError};

use super::{Link, Origin, Relation};

/// Every helper session `agent:<name>:<prefix>` matches, each once.
pub(crate) fn matches(c: &Connection, name: &str, short: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = c.prepare("SELECT agent_id, session_id FROM subagent_runs")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut found: Vec<String> = Vec::new();
    for row in rows {
        let (agent_id, session) = row?;
        let label = agent_id.rsplit_once('-').map_or(agent_id.as_str(), |(label, _)| label);
        if label == name
            && session.get(..short.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(short))
            && !found.contains(&session)
        {
            found.push(session);
        }
    }
    Ok(found)
}

/// The hex of the id a helper got at its spawn: the longest spawn link that prefixes its session.
pub(crate) fn recorded(c: &Connection, name: &str, session: &str) -> rusqlite::Result<Option<String>> {
    let head = format!("agent:{name}:");
    let mut stmt = c.prepare("SELECT from_id FROM links WHERE rel = 'spawned-by'")?;
    let ids = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids
        .iter()
        .filter_map(|id| id.strip_prefix(&head))
        .filter(|hex| hex.len() >= 8 && session.get(..hex.len()).is_some_and(|p| p.eq_ignore_ascii_case(hex)))
        .max_by_key(|hex| hex.len())
        .map(str::to_string))
}

/// The refusal of an id that names more than one helper.
pub(crate) fn names_many(id: &str, n: usize) -> String {
    format!("{id} names {n} helpers; give more of the id")
}

/// The session of `agent:<name>:<prefix>`; a recorded id still names its helper when a later one shares it.
fn session_of(db: &Db, agent: &str) -> teff_store::Result<Option<String>> {
    let Some(rest) = agent.strip_prefix("agent:") else { return Ok(None) };
    let Some((name, short)) = rest.rsplit_once(':') else { return Ok(None) };
    if short.len() < 8 || !short.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let (name, short) = (name.to_string(), short.to_string());
    let (mut sessions, count) = db.read(move |c| {
        let mut sessions = matches(c, &name, &short)?;
        let count = sessions.len();
        if count > 1 {
            let mut owners = Vec::new();
            for session in sessions {
                if recorded(c, &name, &session)?.is_some_and(|hex| hex.eq_ignore_ascii_case(&short)) {
                    owners.push(session);
                }
            }
            sessions = owners;
        }
        Ok((sessions, count))
    })?;
    match sessions.len() {
        1 => Ok(sessions.pop()),
        _ if count == 0 => Ok(None),
        _ => Err(StoreError::Invalid(names_many(agent, count))),
    }
}

/// The stored links of `agent:<name>:<8 hex>` and those of the work its session did.
pub fn of(db: &Db, agent: &str) -> teff_store::Result<Vec<Link>> {
    db.flush()?;
    let Some(session) = session_of(db, agent)? else { return Ok(Vec::new()) };
    of_helper(db, agent, &session)
}

/// As [`of`], for a caller that already knows which helper session the id names.
pub(crate) fn of_helper(db: &Db, agent: &str, session: &str) -> teff_store::Result<Vec<Link>> {
    let (agent, session) = (agent.to_string(), session.to_string());
    let turns = format!("turn:{session}:%");
    type Row = (String, String, String, String, Option<String>, i64);
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT from_id, rel, to_id, origin, evidence, created_at FROM links_all
             WHERE from_id = ?1 OR to_id = ?1
                OR from_id LIKE ?2 OR to_id LIKE ?2
                OR from_id IN (SELECT id FROM changes WHERE session_id = ?3)
                OR to_id IN (SELECT id FROM changes WHERE session_id = ?3)
             ORDER BY created_at, from_id, rel, to_id",
        )?;
        let rows = stmt.query_map(rusqlite::params![agent, turns, session], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        let rows = rows.collect::<rusqlite::Result<Vec<Row>>>()?;
        let mut links = Vec::new();
        for (from, rel, to, origin, evidence, at) in rows {
            let Some(rel) = Relation::parse(&rel) else { continue };
            let Some(origin) = Origin::parse(&origin) else { continue };
            let evidence = evidence
                .filter(|text| !text.is_empty())
                .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
                .unwrap_or_default();
            links.push(Link { from, rel, to, origin, evidence, at });
        }
        Ok(links)
    })
}
