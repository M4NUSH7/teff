//! Positions of SOT tags, kept with each indexed file.

use rusqlite::{OptionalExtension, Transaction, params};

use super::CodeIndex;

// [SOT:sot:positions] The `(line, name)` of each tag in one file's text.
pub fn scan(text: &str) -> Vec<(u32, String)> {
    const OPEN: &str = "[SOT:";
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut rest = line;
        while let Some(at) = rest.find(OPEN) {
            let after = &rest[at + OPEN.len()..];
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if len > 0 && after[len..].starts_with(']') {
                out.push((i as u32 + 1, after[..len].to_string()));
                rest = &after[len + 1..];
            } else {
                rest = after;
            }
        }
    }
    out
}

/// Keeps a tagged edge whose tag row still exists; the edge loop of a reconcile only rewrites calls.
const KEEP_TAGGED: &str = "CREATE TRIGGER IF NOT EXISTS edges_tagged_keep BEFORE DELETE ON edges
WHEN old.rel = 'tagged' AND EXISTS (
  SELECT 1 FROM tags t WHERE t.view = old.view AND t.tag = substr(old.callee, 5)
  AND t.path = CASE WHEN substr(old.caller, 1, 2) = 'f:' THEN substr(old.caller, 3)
                    ELSE (SELECT s.file FROM symbols s WHERE s.id = old.caller AND s.view = old.view) END
)
BEGIN SELECT RAISE(IGNORE); END";

/// Replaces the tag rows of one path of a view; runs in the transaction that writes its symbols.
pub(crate) fn replace(tx: &Transaction, view: i64, path: &str, tags: &[(u32, String)]) -> teff_store::Result<()> {
    tx.execute_batch(KEEP_TAGGED)?;
    tx.execute("DELETE FROM tags WHERE view = ?1 AND path = ?2", params![view, path])?;
    tx.execute(
        "DELETE FROM edges WHERE view = ?1 AND rel = 'tagged' AND (
           caller = ?2
           OR caller IN (SELECT id FROM symbols WHERE view = ?1 AND file = ?3)
           OR (substr(caller, 1, 2) != 'f:' AND caller NOT IN (SELECT id FROM symbols WHERE view = ?1))
         )",
        params![view, format!("f:{path}"), path],
    )?;
    {
        let mut ins = tx.prepare_cached("INSERT OR IGNORE INTO tags (view, path, line, tag) VALUES (?1, ?2, ?3, ?4)")?;
        for (line, tag) in tags {
            ins.execute(params![view, path, i64::from(*line), tag])?;
        }
    }
    // [SOT:sot:tagged-edge] A position links its nearest enclosing symbol, or the file, to `tag:<name>`.
    for (line, tag) in tags {
        let enclosing: Option<String> = tx
            .query_row(
                "SELECT id FROM symbols WHERE view = ?1 AND file = ?2 AND start_line <= ?3 AND end_line >= ?3
                 ORDER BY (end_line - start_line), id LIMIT 1",
                params![view, path, i64::from(*line)],
                |r| r.get(0),
            )
            .optional()?;
        let caller = enclosing.unwrap_or_else(|| format!("f:{path}"));
        tx.prepare_cached(
            "INSERT OR IGNORE INTO edges (view, caller, rel, callee, origin) VALUES (?1, ?2, 'tagged', ?3, 'extracted')",
        )?
        .execute(params![view, caller, format!("tag:{tag}")])?;
    }
    Ok(())
}

/// The rows `code find tag:<name>` prints.
pub fn find(index: &CodeIndex, tag: &str) -> std::result::Result<String, String> {
    let view = index.view();
    let rows: Vec<(String, u32)> = index
        .db()
        .read(|c| {
            let mut stmt = c.prepare("SELECT path, line FROM tags WHERE view = ?1 AND tag = ?2 ORDER BY path, line")?;
            let rows = stmt
                .query_map(params![view, tag], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .map_err(|e| format!("code index error: {e}"))?;
    if rows.is_empty() {
        return Ok("no tags".into());
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|(path, line)| {
            let rec = crate::links::Rec {
                id: format!("f:{path}:{line}"),
                kind: "tag".into(),
                summary: format!("[SOT:{tag}]"),
                links: vec![crate::links::HeadLink {
                    rel: None,
                    id: format!("tag:{tag}"),
                    inferred: false,
                }],
                ..crate::links::Rec::default()
            };
            crate::links::header(&rec)
        })
        .collect();
    Ok(lines.join("\n"))
}
