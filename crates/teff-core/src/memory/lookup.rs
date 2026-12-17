//! Typed lookups over the recall rows: the newest live record and a timeline, no model (47-11).

use std::collections::HashMap;

use rusqlite::params_from_iter;
use rusqlite::types::Value;
use teff_store::{Db, now_ms};

use super::cards::MemCard;
use super::ledger::withheld;
use super::route::Scope;
use super::{MemoryError, Result};

/// Records only: `turn:` rows never answer a `latest` or `timeline` question.
const RECORD_IDS: &str =
    "(r.id GLOB 'adr:*' OR r.id GLOB 'mem:*' OR r.id GLOB 'commit:*' OR r.id GLOB 'dec:*' OR r.id GLOB 'md:*')";

/// Above this many groups a timeline shows each group's newest card only.
const TITLES_ONLY_ABOVE: usize = 20;

/// In-scope records oldest first, grouped by their supersedes chain; titles only when there are many groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timeline {
    pub groups: Vec<Vec<MemCard>>,
    pub titles_only: bool,
}

/// One in-scope recall row.
struct Row {
    id: String,
    kind: String,
    at: i64,
    path: String,
    tag: String,
    text: String,
}

fn card(r: &Row) -> MemCard {
    MemCard {
        id: r.id.clone(),
        date: chrono::DateTime::from_timestamp_millis(r.at)
            .map(|date| date.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        kind: r.kind.clone(),
        tags: r.tag.split_whitespace().map(str::to_string).collect(),
        text: r.text.clone(),
    }
}

/// The rows in `scope`, newest first; `live_only` keeps rows with no `valid_to` or one in the future.
fn rows(db: &Db, scope: &Scope, live_only: bool) -> Result<Vec<Row>> {
    if !scope.is_resolved() {
        return Ok(Vec::new());
    }
    let globs = if scope.paths.is_empty() {
        None
    } else {
        Some(crate::sot::compile(&scope.paths).map_err(MemoryError::Invalid)?)
    };
    let mut conds: Vec<String> = vec![RECORD_IDS.to_string()];
    let mut args: Vec<Value> = Vec::new();
    if let Some(t) = scope.since {
        conds.push("r.at >= ?".to_string());
        args.push(Value::Integer(t));
    }
    if let Some(t) = scope.until {
        conds.push("r.at <= ?".to_string());
        args.push(Value::Integer(t));
    }
    if live_only {
        conds.push("(r.valid_to IS NULL OR r.valid_to > ?)".to_string());
        args.push(Value::Integer(now_ms()));
    }
    if !scope.tags.is_empty() && globs.is_none() {
        let parts: Vec<&str> = scope
            .tags
            .iter()
            .map(|_| "instr(' ' || r.keys_tag || ' ', ' ' || ? || ' ') > 0")
            .collect();
        conds.push(format!("({})", parts.join(" OR ")));
        args.extend(scope.tags.iter().map(|t| Value::Text(t.clone())));
    }
    let filter: String = conds.iter().map(|c| format!(" AND {c}")).collect();
    let sql = format!(
        "SELECT r.id, r.kind, r.at, r.keys_path, r.keys_tag, r.line
         FROM recall_rows r WHERE 1 = 1{filter} ORDER BY r.at DESC, r.id DESC"
    );
    let found = db.read(|c| {
        let mut stmt = c.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok(Row {
                id: r.get(0)?,
                kind: r.get(1)?,
                at: r.get(2)?,
                path: r.get(3)?,
                tag: r.get(4)?,
                text: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let in_scope: Vec<Row> = found
        .into_iter()
        .filter(|r| {
            let tag_hit = scope.tags.iter().any(|t| r.tag.split_whitespace().any(|w| w == t));
            let path_hit = globs
                .as_ref()
                .is_some_and(|g| r.path.split_whitespace().any(|token| g.is_match(token)));
            tag_hit || path_hit
        })
        .collect();
    // A memory the ledger does not vouch for never reaches a prompt.
    let ids: Vec<String> = in_scope.iter().map(|r| r.id.clone()).collect();
    let held = withheld(db, &ids);
    Ok(in_scope.into_iter().filter(|r| !held.contains(&r.id)).collect())
}

/// The `n` newest live in-scope records.
pub fn latest(db: &Db, scope: &Scope, n: usize) -> Result<Vec<MemCard>> {
    let rows = rows(db, scope, true)?;
    Ok(rows.iter().take(n).map(card).collect())
}

// [SOT:mem:lookup] The in-scope records oldest first, a supersedes chain as one group.
pub fn timeline(db: &Db, scope: &Scope) -> Result<Timeline> {
    let mut rows = rows(db, scope, false)?;
    if rows.is_empty() {
        return Ok(Timeline::default());
    }
    rows.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
    let links = db.read(|c| {
        let mut stmt = c.prepare("SELECT id, supersedes FROM memories WHERE supersedes IS NOT NULL")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    let index: HashMap<&str, usize> = rows.iter().enumerate().map(|(i, r)| (r.id.as_str(), i)).collect();
    let mut adjacent: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    for (id, supersedes) in &links {
        let (from, to) = (format!("mem:{id}"), format!("mem:{supersedes}"));
        if let (Some(&a), Some(&b)) = (index.get(from.as_str()), index.get(to.as_str())) {
            adjacent[a].push(b);
            adjacent[b].push(a);
        }
    }
    let mut seen = vec![false; rows.len()];
    let mut groups: Vec<Vec<MemCard>> = Vec::new();
    for start in 0..rows.len() {
        if seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let mut members: Vec<usize> = Vec::new();
        while let Some(i) = stack.pop() {
            members.push(i);
            for &j in &adjacent[i] {
                if !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            }
        }
        members.sort_unstable();
        groups.push(members.iter().map(|&i| card(&rows[i])).collect());
    }
    let titles_only = groups.len() > TITLES_ONLY_ABOVE;
    if titles_only {
        for group in &mut groups {
            let newest = group.pop().expect("a group has a member");
            *group = vec![newest];
        }
    }
    Ok(Timeline { groups, titles_only })
}