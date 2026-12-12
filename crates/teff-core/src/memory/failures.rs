//! The failures view: known failures by path, age, version and whether a later success touched the path (47-14).

use std::collections::HashSet;

use teff_store::Db;

use super::Result;

/// What the view is asked for: the paths, how many days back, the binary version and the current time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureFilter {
    /// A path ending in `/` names a folder.
    pub paths: Vec<String>,
    pub days: u32,
    pub version: Option<String>,
    pub now_ms: i64,
}

/// One failure still worth knowing about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailureRow {
    /// `SESSION:TURN`.
    pub turn_key: String,
    pub tool: String,
    pub path: String,
    pub error: String,
    pub at: i64,
    pub version: Option<String>,
}

const SQL: &str = "SELECT f.session_id, f.turn, f.tool, json_extract(f.paths, '$[0]'), f.error, f.created_at,
        (SELECT json_extract(t.detail, '$.version') FROM turn_facts t
          WHERE t.session_id = f.session_id AND t.turn = f.turn AND t.kind = 'turn' AND json_extract(t.detail, '$.version') IS NOT NULL
          ORDER BY t.created_at DESC, t.seq DESC LIMIT 1)
     FROM turn_facts f, json_each(f.paths) p, json_each(?1) wanted
     WHERE f.kind = 'tool' AND f.error IS NOT NULL
       AND coalesce(json_extract(f.detail, '$.denied'), 0) = 0
       AND f.created_at >= ?2
       AND (p.value = wanted.value
            OR (substr(wanted.value, -1) = '/' AND substr(p.value, 1, length(wanted.value)) = wanted.value))
       AND NOT EXISTS (
            SELECT 1 FROM turn_facts s, json_each(s.paths) sp
             WHERE s.kind = 'tool' AND s.error IS NULL
               AND coalesce(json_extract(s.detail, '$.denied'), 0) = 0
               AND s.tool IS f.tool AND sp.value = p.value
               AND (s.created_at > f.created_at
                    OR (s.created_at = f.created_at AND s.session_id = f.session_id AND s.turn = f.turn AND s.seq > f.seq)))
     ORDER BY f.created_at DESC, f.seq DESC";

// [SOT:mem:failures] Tool facts with an error, within the window and the version, with no later success on the path.
pub fn failures_view(db: &Db, filter: &FailureFilter) -> Result<Vec<FailureRow>> {
    db.flush()?;
    let wanted = serde_json::json!(filter.paths).to_string();
    let since = filter.now_ms - i64::from(filter.days) * 86_400_000;
    let found = db.read(|c| {
        let mut stmt = c.prepare(SQL)?;
        let rows = stmt
            .query_map((wanted.as_str(), since), |r| {
                let session: String = r.get(0)?;
                let turn: u32 = r.get(1)?;
                let tool: Option<String> = r.get(2)?;
                let path: Option<String> = r.get(3)?;
                Ok(FailureRow {
                    turn_key: format!("{session}:{turn}"),
                    tool: tool.unwrap_or_default(),
                    path: path.unwrap_or_default(),
                    error: r.get(4)?,
                    at: r.get(5)?,
                    version: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let mut seen = HashSet::new();
    Ok(found
        .into_iter()
        .filter(|row| match (&filter.version, &row.version) {
            (Some(want), Some(have)) => want == have,
            _ => true,
        })
        .filter(|row| seen.insert((row.path.clone(), row.error.clone())))
        .collect())
}
