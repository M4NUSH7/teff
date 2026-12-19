//! One relation between two typed ids, and the one view of them.

use rusqlite::{Connection, params};
use teff_store::Db;

pub mod agent;
pub mod blob;
pub mod header;
pub mod resolve;

pub use header::{HeadLink, Rec, header};

pub use resolve::resolve;

/// The relations of table `links`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    MadeBy,
    CommittedIn,
    DecidedBy,
    UsedMemory,
    Read,
    Cites,
    Supersedes,
    Tagged,
    RenamedFrom,
    Explains,
    WorksOn,
    SpawnedBy,
}

impl Relation {
    pub const ALL: [Relation; 12] = [
        Relation::MadeBy,
        Relation::CommittedIn,
        Relation::DecidedBy,
        Relation::UsedMemory,
        Relation::Read,
        Relation::Cites,
        Relation::Supersedes,
        Relation::Tagged,
        Relation::RenamedFrom,
        Relation::Explains,
        Relation::WorksOn,
        Relation::SpawnedBy,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Relation::MadeBy => "made-by",
            Relation::CommittedIn => "committed-in",
            Relation::DecidedBy => "decided-by",
            Relation::UsedMemory => "used-memory",
            Relation::Read => "read",
            Relation::Cites => "cites",
            Relation::Supersedes => "supersedes",
            Relation::Tagged => "tagged",
            Relation::RenamedFrom => "renamed-from",
            Relation::Explains => "explains",
            Relation::WorksOn => "works-on",
            Relation::SpawnedBy => "spawned-by",
        }
    }

    pub fn parse(text: &str) -> Option<Relation> {
        Relation::ALL.into_iter().find(|r| r.as_str() == text)
    }
}

/// Who says a link holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Recorded,
    /// The model that inferred it.
    Inferred(String),
}

impl Origin {
    pub fn text(&self) -> String {
        match self {
            Origin::Recorded => "recorded".to_string(),
            Origin::Inferred(model) => format!("inferred:{model}"),
        }
    }

    pub fn parse(text: &str) -> Option<Origin> {
        match text.strip_prefix("inferred:") {
            Some(model) => Some(Origin::Inferred(model.to_string())),
            None => (text == "recorded").then_some(Origin::Recorded),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: String,
    pub rel: Relation,
    pub to: String,
    pub origin: Origin,
    /// The ids an inferred link was inferred from.
    pub evidence: Vec<String>,
    /// Unix milliseconds.
    pub at: i64,
}

// [SOT:links:add] One row per from, relation and to; an inferred link never replaces a recorded one.
pub fn add(conn: &Connection, link: &Link) -> teff_store::Result<()> {
    if matches!(link.origin, Origin::Inferred(_)) && link.evidence.is_empty() {
        return Err(teff_store::StoreError::Invalid("an inferred link needs the ids it was inferred from".into()));
    }
    let evidence = (!link.evidence.is_empty()).then(|| serde_json::to_string(&link.evidence).unwrap_or_default());
    conn.execute(
        "INSERT INTO links (from_id, rel, to_id, origin, evidence, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(from_id, rel, to_id) DO UPDATE SET origin = excluded.origin, evidence = excluded.evidence,
           created_at = excluded.created_at
         WHERE links.origin <> 'recorded'",
        params![link.from, link.rel.as_str(), link.to, link.origin.text(), evidence, link.at],
    )?;
    Ok(())
}

// [SOT:links:of] Every link that starts or ends at `id`.
pub fn of(db: &Db, id: &str) -> teff_store::Result<Vec<Link>> {
    if id.starts_with("agent:") {
        return agent::of(db, id);
    }
    type Row = (String, String, String, String, Option<String>, i64);
    db.flush()?;
    let id = id.to_string();
    let rows: Vec<Row> = db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT from_id, rel, to_id, origin, evidence, created_at FROM links_all
             WHERE from_id = ?1 OR to_id = ?1
             ORDER BY created_at, from_id, rel, to_id",
        )?;
        let rows = stmt.query_map([&id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let mut links: Vec<Link> = Vec::new();
    for (from, rel, to, origin, evidence, at) in rows {
        let Some(rel) = Relation::parse(&rel) else { continue };
        let Some(origin) = Origin::parse(&origin) else { continue };
        let evidence = evidence
            .filter(|text| !text.is_empty())
            .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
            .unwrap_or_default();
        let link = Link { from, rel, to, origin, evidence, at };
        // An older column may hold the same link as a table; the recorded one is kept.
        match links.iter_mut().find(|l| l.rel == rel && l.from == link.from && l.to == link.to) {
            Some(kept) if kept.origin != Origin::Recorded && link.origin == Origin::Recorded => *kept = link,
            Some(_) => {}
            None => links.push(link),
        }
    }
    Ok(links)
}
