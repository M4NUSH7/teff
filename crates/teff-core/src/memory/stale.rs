//! A memory about a symbol goes stale when the symbol's body changes.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::OptionalExtension;
use teff_store::Db;

use super::recall::Hit;
use crate::index::body_hash;
use crate::links::{self, Link, Origin, Relation};

struct Pin {
    raw: String,
    symbol: String,
    pinned: String,
}

fn view_id(code: &Db, root: &Path) -> i64 {
    let path = root.to_string_lossy().into_owned();
    code.read(move |c| {
        let id: Option<i64> = c
            .query_row("SELECT id FROM views WHERE root = ?1", [&path], |r| r.get(0))
            .optional()?;
        Ok(id.unwrap_or(0))
    })
    .unwrap_or(0)
}

fn symbol_span(code: &Db, view: i64, symbol_id: &str) -> Option<(String, u32, u32)> {
    let id = symbol_id.strip_prefix("sym:").unwrap_or(symbol_id).to_string();
    code.read(move |c| {
        Ok(c.query_row(
            "SELECT file, start_line, end_line FROM symbols WHERE view = ?1 AND id = ?2 LIMIT 1",
            rusqlite::params![view, id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u32,
                    r.get::<_, i64>(2)? as u32,
                ))
            },
        )
        .optional()?)
    })
    .ok()
    .flatten()
}

fn body_of(text: &str, start: u32, end: u32) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let s = (start as usize).saturating_sub(1);
    let e = (end as usize).min(lines.len());
    lines.get(s..e).map(|slice| slice.join("\n")).unwrap_or_default()
}

fn evidence_of(code: &Db, view: i64, root: &Path, symbol_id: &str) -> (String, String) {
    let Some((file, start, end)) = symbol_span(code, view, symbol_id) else {
        return (String::new(), String::new());
    };
    let Ok(text) = std::fs::read_to_string(root.join(&file)) else {
        return (String::new(), String::new());
    };
    let body = body_of(&text, start, end);
    (body_hash(&body), crate::sha::sha256_hex(text.as_bytes()))
}

// [SOT:memory:stale-pin] Keeps the body hashes of a new memory's symbols.
pub fn pin(memory: &Db, code: &Db, root: &Path, memory_id: &str, symbols: &[String]) {
    let raw = memory_id.strip_prefix("mem:").unwrap_or(memory_id).to_string();
    let view = view_id(code, root);
    let now = teff_store::now_ms();
    let mut outgoing = Vec::new();
    for symbol in symbols {
        let symbol_id = symbol.strip_prefix("sym:").unwrap_or(symbol);
        let (hash, blob) = evidence_of(code, view, root, symbol_id);
        outgoing.push(Link {
            from: format!("mem:{raw}"),
            rel: Relation::Cites,
            to: format!("sym:{symbol_id}"),
            origin: Origin::Recorded,
            // A symbol that does not resolve is cited but not pinned.
            evidence: if hash.is_empty() { Vec::new() } else { vec![hash, blob] },
            at: now,
        });
    }
    let _ = memory.write(move |tx| {
        tx.execute(
            "DELETE FROM links WHERE from_id = ?1 AND rel = 'cites' AND to_id LIKE 'sym:%' AND origin = 'recorded'",
            rusqlite::params![format!("mem:{raw}")],
        )?;
        for link in &outgoing {
            links::add(tx, link)?;
        }
        tx.execute("UPDATE memories SET stale_since = NULL WHERE id = ?1", rusqlite::params![&raw])?;
        Ok(())
    });
}

// [SOT:mem:stale-by-symbol] Marks memories whose pinned symbols changed, clears it when they are back; the count marked.
pub fn check(memory: &Db, code: &Db, root: &Path) -> usize {
    let view = view_id(code, root);
    let pins: Vec<Pin> = memory
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT from_id, to_id, evidence FROM links
                 WHERE rel = 'cites' AND origin = 'recorded' AND from_id LIKE 'mem:%'
                   AND to_id LIKE 'sym:%' AND evidence IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (from, to, evidence) = row?;
                let pinned = serde_json::from_str::<Vec<String>>(&evidence)
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .unwrap_or_default();
                if !pinned.is_empty() {
                    out.push(Pin {
                        raw: from.strip_prefix("mem:").unwrap_or(&from).to_string(),
                        symbol: to.strip_prefix("sym:").unwrap_or(&to).to_string(),
                        pinned,
                    });
                }
            }
            Ok(out)
        })
        .unwrap_or_default();
    let mut groups: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for pin in pins {
        groups.entry(pin.raw).or_default().push((pin.symbol, pin.pinned));
    }
    let mut states: Vec<(String, bool)> = Vec::with_capacity(groups.len());
    for (raw, pins) in groups {
        let mut healthy = true;
        for (symbol, pinned) in pins {
            let Some((file, start, end)) = symbol_span(code, view, &symbol) else {
                healthy = false;
                break;
            };
            let Ok(text) = std::fs::read_to_string(root.join(&file)) else {
                healthy = false;
                break;
            };
            if body_hash(&body_of(&text, start, end)) != pinned {
                healthy = false;
                break;
            }
        }
        states.push((raw, healthy));
    }
    let now = teff_store::now_ms();
    memory
        .write(move |tx| {
            let mut marked = 0usize;
            for (raw, healthy) in states {
                let current: Option<i64> = match tx
                    .query_row("SELECT stale_since FROM memories WHERE id = ?1", [&raw], |r| r.get(0))
                    .optional()?
                {
                    Some(value) => value,
                    None => continue,
                };
                match (healthy, current) {
                    (false, None) => {
                        tx.execute(
                            "UPDATE memories SET stale_since = ?1 WHERE id = ?2",
                            rusqlite::params![now, &raw],
                        )?;
                        marked += 1;
                    }
                    (true, Some(_)) => {
                        tx.execute("UPDATE memories SET stale_since = NULL WHERE id = ?1", [&raw])?;
                    }
                    _ => {}
                }
            }
            Ok(marked)
        })
        .unwrap_or(0)
}

// [SOT:memory:stale-order] Puts stale rows below fresh ones and marks them.
pub fn order(memory: &Db, hits: &mut [Hit]) {
    if hits.is_empty() {
        return;
    }
    let stale: HashSet<String> = memory
        .read(|c| {
            let mut stmt = c.prepare("SELECT id FROM memories WHERE stale_since IS NOT NULL")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut set = HashSet::new();
            for row in rows {
                set.insert(format!("mem:{}", row?));
            }
            Ok(set)
        })
        .unwrap_or_default();
    if stale.is_empty() {
        return;
    }
    hits.sort_by_key(|h| stale.contains(&h.id));
    for hit in hits.iter_mut() {
        if stale.contains(&hit.id) && !hit.line.contains("stale") {
            hit.line = format!("{} (stale)", hit.line);
        }
    }
}
