//! From a text to the records it names.

use std::path::Path;
use std::process::{Command, Stdio};

use teff_store::Db;

use crate::memory::fts_query;
use crate::memory::ids::{self, TypedId};
use crate::sot::Vocabulary;

/// Shortest hash prefix a typed id may use.
const MIN_PREFIX: usize = 4;
/// Most records a text search returns.
const TEXT_LIMIT: usize = 10;

// [SOT:ids:resolve] The typed ids `text` names: a full id, a unique prefix (every match when two share it), a path, a tag or recall's search.
pub fn resolve(db: &Db, root: &Path, text: &str) -> teff_store::Result<Vec<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    db.flush()?;
    if let Some(id) = ids::resolve(db, text).map_err(|e| teff_store::StoreError::Invalid(e.to_string()))? {
        return Ok(vec![id]);
    }
    if let Some(found) = commit_prefix(db, text)?
        && !found.is_empty()
    {
        return Ok(found);
    }
    match ids::parse(text) {
        Some(TypedId::Commit(sha)) => {
            let lowered = sha.to_ascii_lowercase();
            let found = lookup_like(
                db,
                "SELECT 'commit:' || sha FROM commits WHERE lower(sha) LIKE ?1 ORDER BY sha",
                &format!("{lowered}%"),
            )?;
            if !found.is_empty() {
                return Ok(found);
            }
            let found =
                lookup_like(db, "SELECT id FROM recall_rows WHERE id LIKE ?1 ORDER BY id", &format!("commit:{lowered}%"))?;
            return Ok(found);
        }
        Some(TypedId::Blob(hash)) => {
            if hash.len() == 40 || hash.len() == 64 {
                return Ok(vec![format!("b:{hash}")]);
            }
            let found = blob_prefix(db, &hash.to_ascii_lowercase())?;
            if !found.is_empty() {
                return Ok(found);
            }
            return Ok(vec![format!("b:{hash}")]);
        }
        Some(TypedId::File(path)) => {
            return Ok(if tracked(root, &path) { vec![format!("f:{path}")] } else { Default::default() });
        }
        Some(TypedId::Src(id)) => return Ok(vec![format!("src:{id}")]),
        Some(TypedId::Tag(tag)) => return tag_records(db, &tag),
        Some(TypedId::Agent { name, short }) => return Ok(vec![format!("agent:{name}:{short}")]),
        Some(_) => return Ok(Vec::new()),
        None => {}
    }
    if tracked(root, text) {
        return Ok(vec![format!("f:{text}")]);
    }
    if let Some(keyword) = vocabulary_keyword(root, text) {
        let found = tag_records(db, &keyword)?;
        return Ok(if found.is_empty() { vec![format!("tag:{keyword}")] } else { found });
    }
    text_search(db, text)
}

fn commit_prefix(db: &Db, text: &str) -> teff_store::Result<Option<Vec<String>>> {
    let Some(rest) = text.strip_prefix("commit:").or_else(|| text.strip_prefix("c:")) else {
        return Ok(None);
    };
    if rest.len() < MIN_PREFIX || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let lowered = rest.to_ascii_lowercase();
    let found = lookup_like(
        db,
        "SELECT 'commit:' || sha FROM commits WHERE lower(sha) LIKE ?1 ORDER BY sha",
        &format!("{lowered}%"),
    )?;
    if !found.is_empty() {
        return Ok(Some(found));
    }
    let found = lookup_like(db, "SELECT id FROM recall_rows WHERE id LIKE ?1 ORDER BY id", &format!("commit:{lowered}%"))?;
    Ok((!found.is_empty()).then_some(found))
}

fn blob_prefix(db: &Db, prefix: &str) -> teff_store::Result<Vec<String>> {
    lookup_like(
        db,
        "SELECT from_id FROM links_all WHERE from_id LIKE ?1 UNION SELECT to_id FROM links_all WHERE to_id LIKE ?1 ORDER BY 1",
        &format!("b:{prefix}%"),
    )
}

fn lookup_like(db: &Db, sql: &'static str, pattern: &str) -> teff_store::Result<Vec<String>> {
    let pattern = pattern.to_string();
    db.read(move |c| {
        let mut stmt = c.prepare(sql)?;
        let rows = stmt.query_map([&pattern], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    })
}

fn tracked(root: &Path, path: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn vocabulary_keyword(root: &Path, text: &str) -> Option<String> {
    let vocab = Vocabulary::load(root).ok()?;
    vocab
        .active()
        .find(|k| k.name.as_str() == text || vocab.aliases(&k.name).iter().any(|a| a.as_str() == text))
        .map(|k| k.name.clone())
}

fn tag_records(db: &Db, tag: &str) -> teff_store::Result<Vec<String>> {
    let tag = tag.to_string();
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT id FROM recall_rows WHERE instr(' ' || keys_tag || ' ', ' ' || ?1 || ' ') > 0 ORDER BY at DESC, id",
        )?;
        let rows = stmt.query_map([&tag], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    })
}

fn text_search(db: &Db, text: &str) -> teff_store::Result<Vec<String>> {
    let Some(fts) = fts_query(text) else { return Ok(Vec::new()) };
    let limit = TEXT_LIMIT as i64;
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT r.id FROM recall_fts f JOIN recall_rows r ON r.rowid = f.rowid
             WHERE recall_fts MATCH ?1 ORDER BY bm25(recall_fts), r.at DESC, r.id LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![fts, limit], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    })
}
