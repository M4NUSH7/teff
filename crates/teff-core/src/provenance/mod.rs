//! Which content became which, in which turn, and which commit took it in.

use std::path::Path;

use rusqlite::OptionalExtension;
use teff_store::{Db, new_id, now_ms};

use crate::links::blob::{blob_of, object_format};
use crate::links::{self, Link, Origin, Relation};

pub(crate) mod hook;

/// One edit as it happened.
#[derive(Clone, Copy, Debug)]
pub struct Edit<'a> {
    /// Relative to the project root, with `/`.
    pub path: &'a str,
    /// `None` for a new file.
    pub before: Option<&'a [u8]>,
    pub after: &'a [u8],
    pub session: &'a str,
    pub turn: u32,
    pub call_id: &'a str,
    /// The prompt row of the turn.
    pub decision: Option<&'a str>,
    /// `mem:` ids in the prompt or opened in this turn.
    pub memories: &'a [String],
    /// `f:` and `src:` ids read in this turn before the change.
    pub reads: &'a [String],
}

/// One stored row of `changes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The id its links start from.
    pub id: String,
    pub path: String,
    /// Empty for a new file.
    pub blob_before: String,
    pub blob_after: String,
    pub session: String,
    pub turn: u32,
    pub call_id: String,
    /// Unix milliseconds.
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub change: Change,
    pub links: Vec<Link>,
}

/// One change ready to store, with its already computed blob ids.
struct ChangeRow<'a> {
    path: &'a str,
    before: String,
    after: String,
    session: &'a str,
    turn: u32,
    call_id: &'a str,
    decision: Option<&'a str>,
    memories: &'a [String],
    reads: &'a [String],
}

// [SOT:prov:record] Writes one change and its recorded links.
pub fn record(db: &Db, root: &Path, edit: &Edit<'_>) -> teff_store::Result<()> {
    let format = object_format(root);
    let before = edit.before.map(|bytes| blob_of(bytes, format)).unwrap_or_default();
    let after = blob_of(edit.after, format);
    save(
        db,
        ChangeRow {
            path: edit.path,
            before,
            after,
            session: edit.session,
            turn: edit.turn,
            call_id: edit.call_id,
            decision: edit.decision,
            memories: edit.memories,
            reads: edit.reads,
        },
    )
}

fn save(db: &Db, row: ChangeRow<'_>) -> teff_store::Result<()> {
    let at = now_ms();
    let id = new_id();
    let path = row.path.to_string();
    let session = row.session.to_string();
    let call_id = row.call_id.to_string();
    let turn = i64::from(row.turn);
    let turn_id = {
        let (session, turn) = (row.session, row.turn);
        format!("turn:{session}:{turn}")
    };
    let decision = row.decision.map(|id| {
        if id.starts_with("dec:") {
            id.to_string()
        } else {
            format!("dec:{id}")
        }
    });
    let memories: Vec<String> = row.memories.to_vec();
    let reads: Vec<String> = row.reads.to_vec();
    let (before, after) = (row.before, row.after);
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO changes (id, path, blob_before, blob_after, session_id, turn, call_id, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![id, path, before, after, session, turn, call_id, at],
        )?;
        let link = |rel: Relation, to: String| Link {
            from: id.clone(),
            rel,
            to,
            origin: Origin::Recorded,
            evidence: Vec::new(),
            at,
        };
        links::add(tx, &link(Relation::MadeBy, turn_id.clone()))?;
        if let Some(decision) = &decision {
            links::add(tx, &link(Relation::DecidedBy, decision.clone()))?;
        }
        for memory in &memories {
            links::add(tx, &link(Relation::UsedMemory, memory.clone()))?;
        }
        for read in &reads {
            links::add(
                tx,
                &Link {
                    from: turn_id.clone(),
                    rel: Relation::Read,
                    to: read.clone(),
                    origin: Origin::Recorded,
                    evidence: Vec::new(),
                    at,
                },
            )?;
        }
        Ok(())
    })
}

// [SOT:prov:match-commit] Links every unmatched change whose content is in the commit; `files` are (path, blob).
pub fn match_commit(db: &Db, commit: &str, files: &[(String, String)]) -> teff_store::Result<usize> {
    let to = if commit.starts_with("commit:") {
        commit.to_string()
    } else {
        format!("commit:{commit}")
    };
    let files = files.to_vec();
    let at = now_ms();
    db.write(move |tx| {
        let mut matched = 0usize;
        for (path, blob) in &files {
            let ids: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT c.id FROM changes c
                     WHERE c.path = ?1 AND c.blob_after = ?2
                       AND NOT EXISTS (SELECT 1 FROM links l WHERE l.from_id = c.id AND l.rel = 'committed-in')
                     ORDER BY c.at, c.id",
                )?;
                let rows = stmt.query_map([path, blob], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for id in ids {
                links::add(
                    tx,
                    &Link {
                        from: id,
                        rel: Relation::CommittedIn,
                        to: to.clone(),
                        origin: Origin::Recorded,
                        evidence: Vec::new(),
                        at,
                    },
                )?;
                matched += 1;
            }
        }
        Ok(matched)
    })
}

/// The changes of a path, newest first.
pub fn of_file(db: &Db, path: &str) -> teff_store::Result<Vec<Entry>> {
    db.flush()?;
    let path = path.to_string();
    let changes = db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT id, path, blob_before, blob_after, session_id, turn, call_id, at
             FROM changes WHERE path = ?1 ORDER BY at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([&path], change_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    entries(db, changes)
}

/// The change that produced a content.
pub fn of_blob(db: &Db, blob: &str) -> teff_store::Result<Option<Entry>> {
    db.flush()?;
    let blob = blob.to_string();
    let change = db.read(move |c| {
        Ok(c.query_row(
            "SELECT id, path, blob_before, blob_after, session_id, turn, call_id, at
             FROM changes WHERE blob_after = ?1 ORDER BY at DESC, rowid DESC LIMIT 1",
            [&blob],
            change_row,
        )
        .optional()?)
    })?;
    let Some(change) = change else { return Ok(None) };
    let links = links::of(db, &change.id)?;
    Ok(Some(Entry { change, links }))
}

fn change_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Change> {
    Ok(Change {
        id: r.get(0)?,
        path: r.get(1)?,
        blob_before: r.get(2)?,
        blob_after: r.get(3)?,
        session: r.get(4)?,
        turn: u32::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
        call_id: r.get(6)?,
        at: r.get(7)?,
    })
}

fn entries(db: &Db, changes: Vec<Change>) -> teff_store::Result<Vec<Entry>> {
    let mut out = Vec::with_capacity(changes.len());
    for change in changes {
        let links = links::of(db, &change.id)?;
        out.push(Entry { change, links });
    }
    Ok(out)
}
