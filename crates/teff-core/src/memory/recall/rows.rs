//! Row builders: the SQL that turns source rows into recall rows, the same expressions as the 0022 triggers.

use rusqlite::{Connection, OptionalExtension, params};

use super::{Hit, RecallIndex, RecallKind, RecallRow};

/// One source table and the SELECT that builds its recall rows from the rows after rowid `?1`.
pub(super) struct Source {
    pub name: &'static str,
    pub table: &'static str,
    pub kind: &'static str,
    pub select: &'static str,
}

pub(super) const SOURCES: [Source; 4] = [
    Source {
        name: "decisions",
        table: "prompts",
        kind: "decision",
        select: "SELECT 'dec:' || s.id,
        'decision',
        s.created_at,
        s.created_at,
        NULL,
        'harness',
        'unchecked',
        'dec:' || s.id,
        substr(replace(replace(coalesce(nullif(s.understanding, ''), s.input), char(10), ' '), char(13), ' '), 1, 200),
        s.input,
        '',
        '',
        coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(s.sot_tags) THEN s.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
        strftime('%Y-%m-%d %Y-%m', s.created_at / 1000, 'unixepoch') || ' decision' || coalesce((SELECT ' role:' || role FROM sessions WHERE id = s.session_id), '')
         FROM prompts s WHERE s.rowid > ?1",
    },
    Source {
        name: "turn_summaries",
        table: "turn_summaries",
        kind: "turn",
        select: "SELECT 'turn:' || s.session_id || ':' || s.turn,
        'turn',
        s.created_at,
        s.created_at,
        NULL,
        'harness',
        'unchecked',
        'turn:' || s.session_id || ':' || s.turn,
        substr(replace(replace(s.summary, char(10), ' '), char(13), ' '), 1, 200),
        '',
        coalesce((SELECT group_concat(p, ' ') FROM (SELECT DISTINCT j.value AS p FROM turn_facts f, json_each(CASE WHEN json_valid(f.paths) THEN f.paths ELSE '[]' END) j WHERE f.session_id = s.session_id AND f.turn = s.turn AND typeof(j.value) = 'text' ORDER BY p)), ''),
        '',
        coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(s.sot_tags) THEN s.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
        strftime('%Y-%m-%d %Y-%m', s.created_at / 1000, 'unixepoch') || ' turn status:' || s.status || coalesce((SELECT ' role:' || role FROM sessions WHERE id = s.session_id), '')
         FROM turn_summaries s WHERE s.rowid > ?1",
    },
    Source {
        name: "memories",
        table: "memories",
        kind: "memory",
        select: "SELECT 'mem:' || s.id,
        'memory',
        s.created_at,
        coalesce(s.valid_from, s.created_at),
        s.valid_to,
        s.trust,
        s.verify,
        'mem:' || s.id,
        substr(replace(replace(s.content, char(10), ' '), char(13), ' '), 1, 200),
        coalesce(s.why, ''),
        coalesce((SELECT group_concat(f, ' ') FROM (SELECT DISTINCT s.file AS f FROM json_each(CASE WHEN json_valid(s.symbols) THEN s.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY f)), ''),
        coalesce((SELECT group_concat(n, ' ') FROM (SELECT DISTINCT s.name || ' ' || s.qualified AS n FROM json_each(CASE WHEN json_valid(s.symbols) THEN s.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY n)), ''),
        coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(s.sot_tags) THEN s.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
        strftime('%Y-%m-%d %Y-%m', s.created_at / 1000, 'unixepoch') || ' memory ' || s.type || ' status:' || s.staleness
         FROM memories s WHERE s.rowid > ?1 AND s.deleted_at IS NULL",
    },
    Source {
        name: "commits",
        table: "commits",
        kind: "commit",
        select: "SELECT 'commit:' || substr(s.sha, 1, 8),
        'commit',
        s.at,
        s.at,
        NULL,
        'harness',
        'unchecked',
        'commit:' || substr(s.sha, 1, 8),
        substr(replace(replace(s.subject, char(10), ' '), char(13), ' '), 1, 200),
        '',
        coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(s.paths) THEN s.paths ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
        '',
        '',
        strftime('%Y-%m-%d %Y-%m', s.at / 1000, 'unixepoch') || ' commit ' || substr(s.sha, 1, 8) || coalesce(' branch:' || s.branch, '') || coalesce(' run:' || s.run_id, '') || coalesce((SELECT ' role:' || role FROM sessions WHERE id = s.session_id), '')
         FROM commits s WHERE s.rowid > ?1",
    },
];

/// S1: the trigram table over `line` and `keys_path` and the triggers that keep it in step with every write to `recall_rows`
const TRI_SQL: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS recall_tri USING fts5(id UNINDEXED, line, keys_path, tokenize='trigram');
CREATE TRIGGER IF NOT EXISTS recall_tri_ai AFTER INSERT ON recall_rows BEGIN
  DELETE FROM recall_tri WHERE rowid = NEW.rowid;
  INSERT INTO recall_tri (rowid, id, line, keys_path) VALUES (NEW.rowid, NEW.id, NEW.line, NEW.keys_path);
END;
CREATE TRIGGER IF NOT EXISTS recall_tri_au AFTER UPDATE ON recall_rows BEGIN
  DELETE FROM recall_tri WHERE rowid = OLD.rowid;
  INSERT INTO recall_tri (rowid, id, line, keys_path) VALUES (NEW.rowid, NEW.id, NEW.line, NEW.keys_path);
END;
CREATE TRIGGER IF NOT EXISTS recall_tri_ad AFTER DELETE ON recall_rows BEGIN
  DELETE FROM recall_tri WHERE rowid = OLD.rowid;
END;";

/// The sqlite_master names `TRI_SQL` creates.
pub(super) const TRI_OBJECTS: &str = "('recall_tri', 'recall_tri_ai', 'recall_tri_au', 'recall_tri_ad')";

/// S1: the stemmed table over the six weighted columns and the triggers that keep it in step with every write to `recall_rows`
const STEM_SQL: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS recall_stem USING fts5(line, body, keys_path, keys_symbol, keys_tag, keys_meta, content='recall_rows', content_rowid='rowid', tokenize='porter unicode61');
CREATE TRIGGER IF NOT EXISTS recall_stem_ai AFTER INSERT ON recall_rows WHEN NEW.id NOT GLOB 'dec:*' BEGIN
  INSERT INTO recall_stem (rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta) VALUES (NEW.rowid, NEW.line, NEW.body, NEW.keys_path, NEW.keys_symbol, NEW.keys_tag, NEW.keys_meta);
END;
CREATE TRIGGER IF NOT EXISTS recall_stem_au AFTER UPDATE ON recall_rows WHEN NEW.id NOT GLOB 'dec:*' AND OLD.id NOT GLOB 'dec:*' BEGIN
  INSERT INTO recall_stem (recall_stem, rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta) VALUES ('delete', OLD.rowid, OLD.line, OLD.body, OLD.keys_path, OLD.keys_symbol, OLD.keys_tag, OLD.keys_meta);
  INSERT INTO recall_stem (rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta) VALUES (NEW.rowid, NEW.line, NEW.body, NEW.keys_path, NEW.keys_symbol, NEW.keys_tag, NEW.keys_meta);
END;
CREATE TRIGGER IF NOT EXISTS recall_stem_ad AFTER DELETE ON recall_rows WHEN OLD.id NOT GLOB 'dec:*' BEGIN
  INSERT INTO recall_stem (recall_stem, rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta) VALUES ('delete', OLD.rowid, OLD.line, OLD.body, OLD.keys_path, OLD.keys_symbol, OLD.keys_tag, OLD.keys_meta);
END;";

/// The sqlite_master names `STEM_SQL` creates.
pub(super) const STEM_OBJECTS: &str = "('recall_stem', 'recall_stem_ai', 'recall_stem_au', 'recall_stem_ad')";

const COLUMNS: &str = "id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta";
const UPDATE_SET: &str = "kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta";

pub(super) fn kind_str(kind: RecallKind) -> &'static str {
    match kind {
        RecallKind::Decision => "decision",
        RecallKind::Summary => "turn",
        RecallKind::Memory => "memory",
        RecallKind::Commit => "commit",
    }
}

// [SOT:mem:kind-order] Kind priority: memory, summary, commit, then prompt rows.
pub(super) fn parse_kind(s: &str) -> Option<RecallKind> {
    [RecallKind::Memory, RecallKind::Summary, RecallKind::Commit, RecallKind::Decision]
        .into_iter()
        .find(|k| kind_str(*k) == s || (*k == RecallKind::Decision && s == "prompt"))
}

impl RecallIndex {
    // [SOT:mem:branch-preference] Relevance first; equal scores prefer the session's branch, then the default branch, then others.
    pub(crate) fn prefer_branch(&self, hits: &mut [Hit], session: Option<&str>, default: &str) {
        let branches: Vec<Option<String>> = self
            .db
            .read(|c| {
                let mut out = Vec::with_capacity(hits.len());
                for hit in hits.iter() {
                    let Some(raw) = hit.id.strip_prefix("mem:") else {
                        out.push(None);
                        continue;
                    };
                    let branch = c
                        .query_row("SELECT branch FROM memories WHERE id = ?1", [raw], |r| r.get::<_, Option<String>>(0))
                        .optional()?
                        .flatten();
                    out.push(branch);
                }
                Ok(out)
            })
            .unwrap_or_else(|_| vec![None; hits.len()]);
        let rank = |branch: Option<&str>| -> u8 {
            match branch {
                Some(b) if Some(b) == session => 0,
                Some(b) if b == default => 1,
                _ => 2,
            }
        };
        let mut order: Vec<usize> = (0..hits.len()).collect();
        order.sort_by(|&a, &b| hits[b].score.total_cmp(&hits[a].score));
        // scores within 1e-9 of the best of their group count as equal
        let mut keys = vec![(0usize, 0u8); hits.len()];
        let (mut group, mut best) = (0, f64::INFINITY);
        for &i in &order {
            if best - hits[i].score >= 1e-9 {
                (group, best) = (group + 1, hits[i].score);
            }
            keys[i] = (group, rank(branches.get(i).and_then(|b| b.as_deref())));
        }
        order.sort_by_key(|&i| (keys[i], i));
        let sorted: Vec<Hit> = order.into_iter().filter_map(|i| hits.get(i).cloned()).collect();
        hits.clone_from_slice(&sorted);
        // stale rows stay below fresh ones
        crate::memory::stale::order(&self.db, hits);
    }
}

/// Inserts `r`, or updates the row with its id (never REPLACE: it would skip the FTS delete).
pub(super) fn upsert_in(c: &Connection, r: &RecallRow) -> rusqlite::Result<()> {
    c.execute(
        &format!(
            "INSERT INTO recall_rows ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(id) DO UPDATE SET {UPDATE_SET}"
        ),
        params![
            r.id,
            kind_str(r.kind),
            r.at,
            r.valid_from,
            r.valid_to,
            r.trust.as_str(),
            r.verify.as_str(),
            r.source_ref,
            r.line,
            r.body,
            r.keys.path,
            r.keys.symbol,
            r.keys.tag,
            r.keys.meta
        ],
    )?;
    Ok(())
}

/// Creates the trigram table and its triggers when absent; true when either was missing (the table needs a refill).
pub(super) fn ensure_tri(c: &Connection) -> rusqlite::Result<bool> {
    let have: i64 = c.query_row(&format!("SELECT count(*) FROM sqlite_master WHERE name IN {TRI_OBJECTS}"), [], |r| r.get(0))?;
    if have < 4 {
        c.execute_batch(TRI_SQL)?;
    }
    Ok(have < 4)
}

/// Creates the stemmed table and its triggers when absent; true when either was missing (the table needs a rebuild).
pub(super) fn ensure_stem(c: &Connection) -> rusqlite::Result<bool> {
    let have: i64 = c.query_row(&format!("SELECT count(*) FROM sqlite_master WHERE name IN {STEM_OBJECTS}"), [], |r| r.get(0))?;
    if have < 4 {
        c.execute_batch(STEM_SQL)?;
    }
    Ok(have < 4)
}

/// Refills the trigram table from every recall row.
pub(super) fn tri_fill(c: &Connection) -> rusqlite::Result<()> {
    c.execute("DELETE FROM recall_tri", [])?;
    c.execute("INSERT INTO recall_tri (rowid, id, line, keys_path) SELECT rowid, id, line, keys_path FROM recall_rows", [])?;
    Ok(())
}

/// True when the trigram table holds a different number of entries than there are recall rows.
pub(super) fn tri_drifted(c: &Connection) -> rusqlite::Result<bool> {
    let tri: i64 = c.query_row("SELECT count(*) FROM recall_tri", [], |r| r.get(0))?;
    let rows: i64 = c.query_row("SELECT count(*) FROM recall_rows", [], |r| r.get(0))?;
    Ok(tri != rows)
}

/// Rebuilds the stemmed table from every recall row; prompt rows stay out of it.
pub(super) fn stem_fill(c: &Connection) -> rusqlite::Result<()> {
    c.execute("INSERT INTO recall_stem(recall_stem) VALUES ('rebuild')", [])?;
    c.execute(
        "INSERT INTO recall_stem(recall_stem, rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
         SELECT 'delete', rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta
         FROM recall_rows WHERE id GLOB 'dec:*'",
        [],
    )?;
    Ok(())
}

/// True when the stemmed table indexes a different number of documents than there are recall rows.
pub(super) fn stem_drifted(c: &Connection) -> rusqlite::Result<bool> {
    let stem: i64 = c.query_row("SELECT count(*) FROM recall_stem_docsize", [], |r| r.get(0))?;
    let rows: i64 = c.query_row("SELECT count(*) FROM recall_rows WHERE id NOT GLOB 'dec:*'", [], |r| r.get(0))?;
    Ok(stem != rows)
}

/// Rebuilds the stemmed table from every recall row (a count that drifted).
pub(super) fn stem_repair(c: &Connection) -> rusqlite::Result<()> {
    stem_fill(c)
}

/// Upserts the rows of `s` after rowid `after`; returns the recall rowids it wrote.
pub(super) fn refresh(c: &Connection, s: &Source, after: i64) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = c.prepare(&format!("INSERT INTO recall_rows ({COLUMNS}) {} ON CONFLICT(id) DO UPDATE SET {UPDATE_SET} RETURNING rowid", s.select))?;
    stmt.query_map([after], |r| r.get(0))?.collect()
}

/// Removes trigram entries with no recall row and adds the rows with no entry (a count that drifted).
pub(super) fn tri_repair(c: &Connection) -> rusqlite::Result<()> {
    c.execute("DELETE FROM recall_tri WHERE rowid NOT IN (SELECT rowid FROM recall_rows)", [])?;
    c.execute(
        "INSERT INTO recall_tri (rowid, id, line, keys_path) SELECT rowid, id, line, keys_path FROM recall_rows WHERE rowid NOT IN (SELECT rowid FROM recall_tri)",
        [],
    )?;
    Ok(())
}

/// The highest rowid of the source table, 0 when it is empty.
pub(super) fn top(c: &Connection, s: &Source) -> rusqlite::Result<i64> {
    c.query_row(&format!("SELECT coalesce(max(rowid), 0) FROM {}", s.table), [], |r| r.get(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::Keys;
    use crate::memory::store::{Trust, VerifyState};

    fn row(id: &str) -> RecallRow {
        RecallRow {
            id: id.into(),
            kind: RecallKind::Memory,
            at: 1,
            line: format!("line of {id}"),
            body: String::new(),
            keys: Keys::default(),
            trust: Trust::Harness,
            verify: VerifyState::Verified,
            source_ref: id.into(),
            valid_from: Some(1),
            valid_to: None,
        }
    }

    #[test]
    fn stem_drift_is_seen_and_repaired() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE recall_rows (id TEXT PRIMARY KEY, kind TEXT NOT NULL, at INTEGER NOT NULL, valid_from INTEGER, valid_to INTEGER, trust TEXT NOT NULL, verify TEXT NOT NULL, source_ref TEXT NOT NULL, line TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', keys_path TEXT NOT NULL DEFAULT '', keys_symbol TEXT NOT NULL DEFAULT '', keys_tag TEXT NOT NULL DEFAULT '', keys_meta TEXT NOT NULL DEFAULT '');",
        )
        .unwrap();
        assert!(ensure_stem(&c).unwrap());
        upsert_in(&c, &row("mem:a")).unwrap();
        stem_fill(&c).unwrap();
        assert!(!stem_drifted(&c).unwrap());
        c.execute_batch("DROP TRIGGER recall_stem_ai").unwrap();
        upsert_in(&c, &row("mem:b")).unwrap();
        c.execute_batch(STEM_SQL).unwrap();
        assert!(stem_drifted(&c).unwrap());
        stem_repair(&c).unwrap();
        assert!(!stem_drifted(&c).unwrap());
    }
}
