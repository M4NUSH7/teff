//! Who uses a keyword: tagged files (through the index's walker), and decision, summary and
//! memory rows whose `sot_tags` hold it. Tables without that column count 0.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension};
use teff_store::{Db, StorePaths};

use super::check::tags_in;
use super::vocab::Vocabulary;

/// Files larger than this are not scanned for tags (the index's limit).
const MAX_SCAN_BYTES: u64 = 1024 * 1024;

/// The tables whose rows carry `sot_tags`, as far as they exist.
const TAGGED_TABLES: &[&str] = &["prompts", "turn_summaries", "memories"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub files: usize,
    pub decisions: usize,
    pub memories: usize,
}

impl Usage {
    pub fn is_zero(&self) -> bool {
        self.files == 0 && self.decisions == 0 && self.memories == 0
    }
}

/// The distinct tags in a file; empty when it cannot be read or is too large.
pub(crate) fn read_tags(abs: &Path) -> Vec<String> {
    if let Some(root) = abs
        .ancestors()
        .skip(1)
        .find(|root| StorePaths::at(root.join(".teff").join("state")).code_db().is_file())
        && let Ok(rel) = abs.strip_prefix(root)
        && let Some(tags) = table_file_tags(root, &rel.to_string_lossy().replace('\\', "/"))
    {
        return tags;
    }
    walk_tags(abs)
}

/// The keyword names of the project's vocabulary; `None` when it has no `sot.toml`.
fn vocabulary_names(root: &Path) -> Option<HashSet<String>> {
    if !root.join(".teff").join("sot.toml").is_file() {
        return None;
    }
    let v = Vocabulary::load(root).ok()?;
    Some(v.all().iter().map(|k| k.name.clone()).collect())
}

/// The distinct tags of one path from the code table, when its view is indexed.
fn table_file_tags(root: &Path, rel: &str) -> Option<Vec<String>> {
    let c = indexed_connection(root)?;
    let indexed: i64 = c
        .query_row(
            "SELECT count(*) FROM index_files WHERE view = 0 AND path = ?1 AND lang IS NOT NULL",
            [rel],
            |r| r.get(0),
        )
        .ok()?;
    if indexed == 0 {
        return None;
    }
    let tags: Vec<String> = {
        let mut stmt = c
            .prepare("SELECT DISTINCT tag FROM tags WHERE view = 0 AND path = ?1 ORDER BY tag")
            .ok()?;
        let rows = stmt.query_map([rel], |r| r.get::<_, String>(0)).ok()?;
        rows.flatten().collect()
    };
    if let Some(names) = vocabulary_names(root)
        && tags.iter().any(|t| !names.contains(t))
    {
        return None;
    }
    Some(tags)
}

/// A read connection to the code file when the view has indexed files.
fn indexed_connection(root: &Path) -> Option<Connection> {
    let path = StorePaths::at(root.join(".teff").join("state")).code_db();
    if !path.is_file() {
        return None;
    }
    let c = Connection::open(&path).ok()?;
    let indexed: i64 = c
        .query_row(
            "SELECT count(*) FROM index_files WHERE view = 0 AND lang IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .ok()?;
    (indexed > 0).then_some(c)
}

/// The tags of one file read from its text; empty when it cannot be read or is too large.
fn walk_tags(abs: &Path) -> Vec<String> {
    if std::fs::metadata(abs).map_or(true, |m| m.len() > MAX_SCAN_BYTES) {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(abs) else {
        return Vec::new();
    };
    let mut tags: Vec<String> = tags_in(&String::from_utf8_lossy(&bytes))
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

/// The tag rows of the indexed view, by tag; `None` when the view is not indexed.
fn table_tags(root: &Path) -> Option<BTreeMap<String, Vec<String>>> {
    let c = indexed_connection(root)?;
    let mut indexed: HashSet<String> = HashSet::new();
    {
        let mut stmt = c
            .prepare("SELECT path FROM index_files WHERE view = 0 AND lang IS NOT NULL")
            .ok()?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).ok()?;
        indexed.extend(rows.flatten());
    }
    let names = vocabulary_names(root);
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut stale: HashSet<String> = HashSet::new();
    {
        let mut stmt = c
            .prepare("SELECT tag, path FROM tags WHERE view = 0 ORDER BY tag, path")
            .ok()?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .ok()?;
        for (tag, path) in rows.flatten() {
            if names.as_ref().is_some_and(|n| !n.contains(&tag)) {
                stale.insert(path);
                continue;
            }
            let files = out.entry(tag).or_default();
            if files.last() != Some(&path) {
                files.push(path);
            }
        }
    }
    let mut walker = crate::index::walker(root);
    walker.filter_entry(|e| e.file_name() != ".git");
    for entry in walker.build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        if indexed.contains(&rel) && !stale.contains(&rel) {
            continue;
        }
        for tag in walk_tags(entry.path()) {
            out.entry(tag).or_default().push(rel.clone());
        }
    }
    for files in out.values_mut() {
        files.sort();
        files.dedup();
    }
    Some(out)
}

/// Every tag found in the project, with the files (project-relative, sorted) carrying it.
pub fn tagged_files(root: &Path) -> BTreeMap<String, Vec<String>> {
    if let Some(found) = table_tags(root) {
        return found;
    }
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut walker = crate::index::walker(root);
    walker.filter_entry(|e| e.file_name() != ".git");
    for entry in walker.build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        for tag in walk_tags(entry.path()) {
            out.entry(tag).or_default().push(rel.clone());
        }
    }
    for files in out.values_mut() {
        files.sort();
    }
    out
}

pub(crate) fn has_column(c: &Connection, table: &str, column: &str) -> bool {
    c.query_row(
        "SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2",
        (table, column),
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

/// Rows of `table` whose `sot_tags` contain `name`; 0 without the column.
fn tagged_rows(c: &Connection, table: &str, name: &str) -> usize {
    if !has_column(c, table, "sot_tags") {
        return 0;
    }
    let sql = format!(
        "SELECT COUNT(*) FROM {table} WHERE EXISTS \
         (SELECT 1 FROM json_each(CASE WHEN json_valid(sot_tags) THEN sot_tags ELSE '[]' END) \
          WHERE value = ?1)"
    );
    c.query_row(&sql, (name,), |r| r.get::<_, i64>(0)).map_or(0, |n| n as usize)
}

/// Files, decisions and memories using `name`; `files` comes from [`tagged_files`].
pub fn usage(files: &BTreeMap<String, Vec<String>>, db: Option<&Db>, name: &str) -> Usage {
    let (decisions, memories) = db
        .and_then(|db| {
            db.read(|c| Ok((tagged_rows(c, "prompts", name), tagged_rows(c, "memories", name))))
                .ok()
        })
        .unwrap_or((0, 0));
    Usage {
        files: files.get(name).map_or(0, Vec::len),
        decisions,
        memories,
    }
}

/// `sot_untagged` by kind: files, decisions, memories.
pub fn untagged_counts(db: Option<&Db>) -> Usage {
    let Some(db) = db else { return Usage::default() };
    db.read(|c| {
        let mut out = Usage::default();
        let mut stmt = c.prepare("SELECT kind, COUNT(*) FROM sot_untagged GROUP BY kind")?;
        let found = stmt.query_map((), |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in found {
            let (kind, n) = row?;
            match kind.as_str() {
                "file" => out.files = n as usize,
                "decision" => out.decisions = n as usize,
                _ => out.memories = n as usize,
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

/// Every untagged item as `(kind, ref)`, by kind then ref.
pub fn untagged(db: Option<&Db>) -> Vec<(String, String)> {
    let Some(db) = db else { return Vec::new() };
    db.read(|c| {
        let mut stmt = c.prepare("SELECT kind, ref FROM sot_untagged ORDER BY kind, ref")?;
        let found = stmt.query_map((), |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(found.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap_or_default()
}

/// Renames `from` to `to` in the `sot_tags` of every table that has the column, in the
/// caller's transaction. Returns the rows changed.
pub(crate) fn rename_rows(c: &Connection, from: &str, to: &str) -> rusqlite::Result<usize> {
    let mut changed = 0;
    for table in TAGGED_TABLES {
        if !has_column(c, table, "sot_tags") {
            continue;
        }
        let sql = format!(
            "UPDATE {table} SET sot_tags = (SELECT json_group_array(CASE WHEN value = ?1 THEN ?2 ELSE value END) \
             FROM json_each({table}.sot_tags)) \
             WHERE json_valid(sot_tags) AND EXISTS (SELECT 1 FROM json_each({table}.sot_tags) WHERE value = ?1)"
        );
        changed += c.execute(&sql, (from, to))?;
    }
    Ok(changed)
}
