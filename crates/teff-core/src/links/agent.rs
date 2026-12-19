//! The links of a helper agent, joined through its own session.

use teff_store::Db;

use super::{Link, Origin, Relation};

/// The session of `agent:<name>:<prefix>`, found in the helper runs.
fn session_of(db: &Db, agent: &str) -> teff_store::Result<Option<String>> {
    let Some(rest) = agent.strip_prefix("agent:") else { return Ok(None) };
    let Some((name, short)) = rest.rsplit_once(':') else { return Ok(None) };
    if short.len() < 8 || !short.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let (name, short) = (name.to_string(), short.to_string());
    db.read(move |c| {
        let mut stmt = c.prepare("SELECT agent_id, session_id FROM subagent_runs")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (agent_id, session) = row?;
            let label = agent_id.rsplit_once('-').map_or(agent_id.as_str(), |(label, _)| label);
            if label == name
                && session.get(..short.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(&short))
            {
                return Ok(Some(session));
            }
        }
        Ok(None)
    })
}

/// The stored links of `agent:<name>:<8 hex>` and those of the work its session did.
pub fn of(db: &Db, agent: &str) -> teff_store::Result<Vec<Link>> {
    db.flush()?;
    let Some(session) = session_of(db, agent)? else { return Ok(Vec::new()) };
    let agent = agent.to_string();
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
