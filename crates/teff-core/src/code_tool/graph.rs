//! Answers from the code graph: paths, effects, cards, topics and hubs.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};

use rusqlite::{Connection, params};

use crate::index::CodeIndex;
use crate::links::{HeadLink, Rec, header};
use crate::tokens;

type RawEdge = (String, String, String, String);
type RelEdge = (String, String, String);
type Pair = (String, String);
type Adjacency = HashMap<String, Vec<RelEdge>>;
type ReverseAdjacency = HashMap<String, Vec<Pair>>;
type Distances = HashMap<String, usize>;
type Parents = HashMap<String, (String, String, String)>;
type ChainStep = (String, String, String, String);
type CommitRow = (String, i64, String);
type LinksByNode = HashMap<String, Vec<HeadLink>>;
type TagsByFile = HashMap<String, Vec<String>>;
type TagsByNode = HashMap<String, Vec<String>>;
type Counts = HashMap<String, usize>;

const SYMBOL_SELECT: &str = "SELECT id, file, name, qualified, kind, signature, start_line, end_line, exported, rank FROM symbols";

#[derive(Clone)]
struct Sym {
    id: String,
    file: String,
    name: String,
    qualified: String,
    kind: String,
    signature: String,
    start_line: u32,
    end_line: u32,
    exported: bool,
    rank: f64,
}

struct NodeInfo {
    kind: String,
    summary: String,
}

enum Pick<T> {
    One(T),
    List(String),
}

fn err<E: std::fmt::Display>(e: E) -> String {
    format!("code index error: {e}")
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sym_summary(s: &Sym) -> String {
    format!(
        "{} {} {}:{}-{}",
        s.name,
        one_line(&s.signature),
        s.file,
        s.start_line,
        s.end_line
    )
}

fn shown_id(typed: bool, id: &str) -> String {
    if typed && !id.contains(':') {
        format!("sym:{id}")
    } else {
        id.to_string()
    }
}

fn row(
    typed: bool,
    id: &str,
    kind: &str,
    at: Option<i64>,
    summary: &str,
    links: Vec<HeadLink>,
) -> String {
    header(&Rec {
        id: shown_id(typed, id),
        kind: kind.to_string(),
        at,
        summary: summary.to_string(),
        links,
        stale: false,
    })
}

fn sym_row(typed: bool, s: &Sym) -> String {
    row(typed, &s.id, &s.kind, None, &sym_summary(s), Vec::new())
}

fn map_sym(r: &rusqlite::Row<'_>) -> rusqlite::Result<Sym> {
    Ok(Sym {
        id: r.get(0)?,
        file: r.get(1)?,
        name: r.get(2)?,
        qualified: r.get(3)?,
        kind: r.get(4)?,
        signature: r.get(5)?,
        start_line: r.get::<_, i64>(6)? as u32,
        end_line: r.get::<_, i64>(7)? as u32,
        exported: r.get::<_, i64>(8)? != 0,
        rank: r.get(9)?,
    })
}

fn sym_by_id(c: &Connection, view: i64, id: &str) -> Result<Option<Sym>, String> {
    let mut stmt = c
        .prepare(&format!("{SYMBOL_SELECT} WHERE view = ?1 AND id = ?2"))
        .map_err(err)?;
    let mut rows = stmt.query_map(params![view, id], map_sym).map_err(err)?;
    rows.next().transpose().map_err(err)
}

fn syms_by_name(c: &Connection, view: i64, text: &str) -> Result<Vec<Sym>, String> {
    let lower = text.to_ascii_lowercase();
    let mut stmt = c
        .prepare(&format!(
            "{SYMBOL_SELECT} WHERE view = ?1 AND (name = ?2 OR qualified = ?2 OR name_lc = ?3)
             ORDER BY file, start_line, id"
        ))
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view, text, lower], map_sym)
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn syms_in_file(c: &Connection, view: i64, path: &str) -> Result<Vec<Sym>, String> {
    let mut stmt = c
        .prepare(&format!(
            "{SYMBOL_SELECT} WHERE view = ?1 AND file = ?2 ORDER BY start_line, id"
        ))
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view, path], map_sym)
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn all_syms(c: &Connection, view: i64) -> Result<Vec<Sym>, String> {
    let mut stmt = c
        .prepare(&format!("{SYMBOL_SELECT} WHERE view = ?1 ORDER BY id"))
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], map_sym)
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn file_in_view(c: &Connection, view: i64, path: &str) -> Result<bool, String> {
    let n: i64 = c
        .query_row(
            "SELECT (SELECT count(*) FROM index_files WHERE view = ?1 AND path = ?2)
                  + (SELECT count(*) FROM view_files WHERE view = ?1 AND path = ?2)",
            params![view, path],
            |r| r.get(0),
        )
        .map_err(err)?;
    Ok(n > 0)
}

fn describe_node(c: &Connection, view: i64, id: &str) -> Result<NodeInfo, String> {
    if let Some(path) = id.strip_prefix("f:") {
        return Ok(NodeInfo { kind: "file".into(), summary: path.to_string() });
    }
    if let Some(name) = id.strip_prefix("pkg:") {
        return Ok(NodeInfo { kind: "package".into(), summary: name.to_string() });
    }
    if let Some(name) = id.strip_prefix("tag:") {
        return Ok(NodeInfo { kind: "tag".into(), summary: name.to_string() });
    }
    if let Some(s) = sym_by_id(c, view, id)? {
        return Ok(NodeInfo { kind: s.kind.clone(), summary: sym_summary(&s) });
    }
    Ok(NodeInfo { kind: "node".into(), summary: id.to_string() })
}

fn plain_node_row(
    typed: bool,
    c: &Connection,
    view: i64,
    id: &str,
) -> Result<String, String> {
    let info = describe_node(c, view, id)?;
    Ok(row(typed, id, &info.kind, None, &info.summary, Vec::new()))
}

fn list_symbols(typed: bool, asked: &str, syms: &[Sym]) -> String {
    let mut out = format!("`{asked}` matches {} symbols; use the symbol id:", syms.len());
    for s in syms {
        out.push('\n');
        out.push_str(&sym_row(typed, s));
    }
    out
}

fn finish_syms(typed: bool, asked: &str, syms: Vec<Sym>) -> Result<Pick<Sym>, String> {
    if syms.is_empty() {
        return Err(format!("unknown symbol {asked}"));
    }
    if syms.len() == 1 && let Some(one) = syms.first() {
        return Ok(Pick::One(one.clone()));
    }
    Ok(Pick::List(list_symbols(typed, asked, &syms)))
}

fn resolve_node(
    c: &Connection,
    view: i64,
    typed: bool,
    text: &str,
) -> Result<Pick<String>, String> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("sym:") {
        return match sym_by_id(c, view, rest)? {
            Some(_) => Ok(Pick::One(rest.to_string())),
            None => Err(format!("unknown symbol id {rest}; use code find")),
        };
    }
    if text.starts_with("f:") || text.starts_with("pkg:") || text.starts_with("tag:") {
        return Ok(Pick::One(text.to_string()));
    }
    if sym_by_id(c, view, text)?.is_some() {
        return Ok(Pick::One(text.to_string()));
    }
    let path = text.strip_prefix("./").unwrap_or(text);
    if file_in_view(c, view, path)? {
        return Ok(Pick::One(format!("f:{path}")));
    }
    let syms = syms_by_name(c, view, text)?;
    if !syms.is_empty() {
        return match finish_syms(typed, text, syms)? {
            Pick::One(s) => Ok(Pick::One(s.id)),
            Pick::List(list) => Ok(Pick::List(list)),
        };
    }
    if path.contains('/') {
        return Ok(Pick::One(format!("f:{path}")));
    }
    Err(format!("unknown symbol id {text}; use code find"))
}

fn resolve_symbol(
    c: &Connection,
    view: i64,
    typed: bool,
    text: &str,
) -> Result<Pick<Sym>, String> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("sym:") {
        return match sym_by_id(c, view, rest)? {
            Some(s) => Ok(Pick::One(s)),
            None => Err(format!("unknown symbol id {rest}; use code find")),
        };
    }
    if let Some(rest) = text.strip_prefix("f:") {
        let syms = syms_in_file(c, view, rest)?;
        return finish_syms(typed, text, syms);
    }
    if let Some(s) = sym_by_id(c, view, text)? {
        return Ok(Pick::One(s));
    }
    let syms = syms_by_name(c, view, text)?;
    if !syms.is_empty() {
        return finish_syms(typed, text, syms);
    }
    let path = text.strip_prefix("./").unwrap_or(text);
    let file_syms = if file_in_view(c, view, path)? { syms_in_file(c, view, path)? } else { Vec::new() };
    if !file_syms.is_empty() {
        return finish_syms(typed, text, file_syms);
    }
    Err(format!("unknown symbol {text}"))
}

fn edges_out(c: &Connection, view: i64, src: &str) -> Result<Vec<RelEdge>, String> {
    let mut stmt = c
        .prepare(
            "SELECT rel, callee, origin FROM edges
             WHERE view = ?1 AND caller = ?2 ORDER BY rel, callee, origin",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view, src], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn edges_in(c: &Connection, view: i64, dst: &str) -> Result<Vec<RelEdge>, String> {
    let mut stmt = c
        .prepare(
            "SELECT rel, caller, origin FROM edges
             WHERE view = ?1 AND callee = ?2 ORDER BY rel, caller, origin",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view, dst], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn adjacency(c: &Connection, view: i64) -> Result<Adjacency, String> {
    let mut stmt = c
        .prepare(
            "SELECT caller, rel, callee, origin FROM edges
             WHERE view = ?1 AND rel IN ('calls','imports','uses-type','implements')
             ORDER BY caller, rel, callee, origin",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<RawEdge>>>()
        .map_err(err)?;
    let mut adj: Adjacency = HashMap::new();
    for (caller, rel, callee, origin) in rows {
        adj.entry(caller).or_default().push((rel, callee, origin));
    }
    Ok(adj)
}

fn reverse_adjacency(c: &Connection, view: i64) -> Result<ReverseAdjacency, String> {
    let mut stmt = c
        .prepare(
            "SELECT caller, callee, origin FROM edges
             WHERE view = ?1 AND rel IN ('calls','imports','uses-type','implements')
             ORDER BY callee, caller, origin",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    let mut rev: ReverseAdjacency = HashMap::new();
    for (caller, callee, origin) in rows {
        rev.entry(callee).or_default().push((caller, origin));
    }
    Ok(rev)
}

fn distances(adj: &Adjacency, start: &str) -> Distances {
    let mut dist: Distances = HashMap::new();
    dist.insert(start.to_string(), 0);
    let mut queue = VecDeque::new();
    queue.push_back(start.to_string());
    while let Some(cur) = queue.pop_front() {
        let Some(&d) = dist.get(&cur) else { continue };
        if d >= 8 {
            continue;
        }
        let Some(nexts) = adj.get(&cur) else { continue };
        for (_, other, _) in nexts {
            if !dist.contains_key(other) {
                dist.insert(other.clone(), d + 1);
                queue.push_back(other.clone());
            }
        }
    }
    dist
}

fn backward_any(rev: &ReverseAdjacency, start: &str) -> (Distances, HashSet<String>) {
    let mut dist: Distances = HashMap::new();
    let mut inferred_on_path: HashSet<String> = HashSet::new();
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(start.to_string());
    let mut queue = VecDeque::new();
    queue.push_back((start.to_string(), 0usize, false));
    while let Some((cur, d, had_inferred)) = queue.pop_front() {
        if d >= 4 {
            continue;
        }
        let Some(preds) = rev.get(&cur) else { continue };
        for (pred, origin) in preds {
            if !visited.insert(pred.clone()) {
                continue;
            }
            let nd = d + 1;
            dist.insert(pred.clone(), nd);
            let via_inferred = had_inferred || origin != "extracted";
            if via_inferred {
                inferred_on_path.insert(pred.clone());
            }
            queue.push_back((pred.clone(), nd, via_inferred));
        }
    }
    (dist, inferred_on_path)
}

fn backward_extracted(rev: &ReverseAdjacency, start: &str) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(start.to_string());
    let mut queue = VecDeque::new();
    queue.push_back((start.to_string(), 0usize));
    while let Some((cur, d)) = queue.pop_front() {
        if d >= 4 {
            continue;
        }
        let Some(preds) = rev.get(&cur) else { continue };
        for (pred, origin) in preds {
            if origin == "extracted" && seen.insert(pred.clone()) {
                queue.push_back((pred.clone(), d + 1));
            }
        }
    }
    seen.remove(start);
    seen
}

fn test_callers(
    c: &Connection,
    view: i64,
    targets: &HashSet<String>,
) -> Result<Vec<String>, String> {
    let mut stmt = c
        .prepare(
            "SELECT caller, callee FROM edges WHERE view = ?1 AND rel = 'tests'
             ORDER BY caller, callee",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    let mut set: HashSet<String> = HashSet::new();
    for (caller, callee) in rows {
        if targets.contains(&callee) {
            set.insert(caller);
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    Ok(out)
}

fn test_row(typed: bool, c: &Connection, view: i64, id: &str) -> Result<String, String> {
    if let Some(s) = sym_by_id(c, view, id)? {
        return Ok(row(
            typed,
            &s.id,
            "test",
            None,
            &format!("{}  {}", s.file, s.name),
            Vec::new(),
        ));
    }
    plain_node_row(typed, c, view, id)
}

fn tags_in_file(c: &Connection, view: i64, path: &str) -> Result<Vec<String>, String> {
    let mut stmt = c
        .prepare("SELECT DISTINCT tag FROM tags WHERE view = ?1 AND path = ?2 ORDER BY tag")
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view, path], |r| r.get::<_, String>(0))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn last_changes(c: &Connection, path: &str, limit: usize) -> Result<Vec<CommitRow>, String> {
    let mut stmt = c
        .prepare(
            "SELECT c.sha, c.at, c.subject FROM h_files f JOIN h_commits c ON c.sha = f.sha
             WHERE f.path = ?1 ORDER BY c.at DESC, c.sha DESC LIMIT ?2",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![path, limit as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    Ok(rows)
}

fn query_tags(c: &Connection, view: i64) -> Result<(TagsByFile, TagsByNode), String> {
    let mut by_file: TagsByFile = HashMap::new();
    let mut stmt = c
        .prepare("SELECT path, tag FROM tags WHERE view = ?1 ORDER BY path, tag")
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    for (path, tag) in rows {
        by_file.entry(path).or_default().push(tag);
    }
    let mut by_node: TagsByNode = HashMap::new();
    let mut stmt = c
        .prepare(
            "SELECT caller, callee FROM edges WHERE view = ?1 AND rel = 'tagged'
             ORDER BY caller, callee",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    for (caller, callee) in rows {
        let tag = callee.strip_prefix("tag:").unwrap_or(&callee).to_string();
        by_node.entry(caller).or_default().push(tag);
    }
    Ok((by_file, by_node))
}

fn query_links(c: &Connection, view: i64) -> Result<LinksByNode, String> {
    let mut stmt = c
        .prepare(
            "SELECT caller, rel, callee, origin FROM edges WHERE view = ?1
             ORDER BY caller, rel, callee, origin",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<RawEdge>>>()
        .map_err(err)?;
    let mut map: LinksByNode = HashMap::new();
    for (caller, rel, callee, origin) in rows {
        let inferred = origin != "extracted";
        map.entry(caller.clone()).or_default().push(HeadLink {
            rel: None,
            id: format!("{rel}:{callee}"),
            inferred,
        });
        map.entry(callee).or_default().push(HeadLink {
            rel: None,
            id: format!("{rel}<:{caller}"),
            inferred,
        });
    }
    Ok(map)
}

fn do_path(
    c: &Connection,
    view: i64,
    typed: bool,
    from_text: &str,
    to_text: &str,
) -> Result<String, String> {
    let from = match resolve_node(c, view, typed, from_text)? {
        Pick::One(id) => id,
        Pick::List(list) => return Ok(list),
    };
    let to = match resolve_node(c, view, typed, to_text)? {
        Pick::One(id) => id,
        Pick::List(list) => return Ok(list),
    };
    if from == to {
        return plain_node_row(typed, c, view, &from);
    }
    let adj = adjacency(c, view)?;
    let mut visited: HashSet<String> = HashSet::new();
    let mut parents: Parents = HashMap::new();
    let mut queue: VecDeque<(String, u8)> = VecDeque::new();
    visited.insert(from.clone());
    queue.push_back((from.clone(), 0));
    let mut found = false;
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= 8 {
            continue;
        }
        let Some(nexts) = adj.get(&cur) else { continue };
        for (rel, dest, origin) in nexts {
            if !visited.insert(dest.clone()) {
                continue;
            }
            parents.insert(dest.clone(), (cur.clone(), rel.clone(), origin.clone()));
            if dest.as_str() == to.as_str() {
                found = true;
                break;
            }
            queue.push_back((dest.clone(), depth + 1));
        }
        if found {
            break;
        }
    }
    if !found {
        let da = distances(&adj, &from);
        let db = distances(&adj, &to);
        let mut common: Vec<(usize, String)> = Vec::new();
        for (node, a) in &da {
            if node == &from || node == &to {
                continue;
            }
            if let Some(b) = db.get(node) {
                common.push((*a + *b, node.clone()));
            }
        }
        common.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
        common.truncate(5);
        let mut out = String::from("no path within 8 steps");
        if !common.is_empty() {
            out.push_str("\nnearest common neighbours:");
            for (_, node) in common {
                let info = describe_node(c, view, &node)?;
                out.push('\n');
                out.push_str(&row(typed, &node, &info.kind, None, &info.summary, Vec::new()));
            }
        }
        return Ok(out);
    }
    let mut chain: Vec<ChainStep> = Vec::new();
    let mut cur = to.clone();
    while cur != from {
        let Some(step) = parents.get(&cur) else { break };
        chain.push((step.0.clone(), step.1.clone(), step.2.clone(), cur.clone()));
        cur = step.0.clone();
    }
    chain.reverse();
    let info = describe_node(c, view, &from)?;
    let mut lines = vec![row(typed, &from, &info.kind, None, &info.summary, Vec::new())];
    for (_, rel, origin, next) in chain {
        let info = describe_node(c, view, &next)?;
        let summary = format!("{rel} {origin} {}", info.summary);
        lines.push(row(typed, &next, &info.kind, None, &summary, Vec::new()));
    }
    Ok(lines.join("\n"))
}

fn do_affected(
    c: &Connection,
    view: i64,
    typed: bool,
    thing_text: &str,
) -> Result<String, String> {
    let thing = match resolve_node(c, view, typed, thing_text)? {
        Pick::One(id) => id,
        Pick::List(list) => return Ok(list),
    };
    let rev = reverse_adjacency(c, view)?;
    let (dist, inferred_on_path) = backward_any(&rev, &thing);
    let extracted = backward_extracted(&rev, &thing);
    let inferred_only: HashSet<String> =
        dist.keys().filter(|id| !extracted.contains(*id)).cloned().collect();
    let total = dist.len();
    let cap = 60usize;
    let mut shown = 0usize;
    let mut lines: Vec<String> = Vec::new();
    for d in 1..=4usize {
        if shown >= cap {
            break;
        }
        let mut ids: Vec<String> = dist
            .iter()
            .filter(|(id, dd)| **dd == d && !inferred_only.contains(*id))
            .map(|(id, _)| id.clone())
            .collect();
        if ids.is_empty() {
            continue;
        }
        ids.sort();
        lines.push(format!("distance {d}:"));
        for id in ids {
            if shown >= cap {
                break;
            }
            let info = describe_node(c, view, &id)?;
            let summary = if inferred_on_path.contains(&id) {
                format!("{} (inferred)", info.summary)
            } else {
                info.summary
            };
            lines.push(row(typed, &id, &info.kind, None, &summary, Vec::new()));
            shown += 1;
        }
    }
    if !inferred_only.is_empty() && shown < cap {
        let mut ids: Vec<String> = inferred_only.iter().cloned().collect();
        ids.sort_by(|a, b| dist.get(a).cmp(&dist.get(b)).then_with(|| a.cmp(b)));
        lines.push(format!("inferred only ({}):", inferred_only.len()));
        for id in ids {
            if shown >= cap {
                break;
            }
            let info = describe_node(c, view, &id)?;
            let summary = format!("{} (inferred)", info.summary);
            lines.push(row(typed, &id, &info.kind, None, &summary, Vec::new()));
            shown += 1;
        }
    }
    let mut targets: HashSet<String> = dist.keys().cloned().collect();
    targets.insert(thing.clone());
    let test_ids = test_callers(c, view, &targets)?;
    lines.push("tests to run:".into());
    for id in &test_ids {
        lines.push(test_row(typed, c, view, id)?);
    }
    let rest = total.saturating_sub(shown);
    let noun = if test_ids.len() == 1 { "test" } else { "tests" };
    let count = if rest > 0 {
        format!(
            "{total} affected, {shown} shown, {rest} more; {} {noun} to run",
            test_ids.len()
        )
    } else {
        format!("{total} affected; {} {noun} to run", test_ids.len())
    };
    lines.push(count);
    Ok(lines.join("\n"))
}

fn do_explain(
    c: &Connection,
    view: i64,
    typed: bool,
    text: &str,
) -> Result<String, String> {
    let sym = match resolve_symbol(c, view, typed, text)? {
        Pick::One(s) => s,
        Pick::List(list) => return Ok(list),
    };
    let id = sym.id.clone();
    let mut lines = vec![sym_row(typed, &sym)];
    lines.push(format!("signature: {}", one_line(&sym.signature)));
    lines.push(format!("file: {}:{}-{}", sym.file, sym.start_line, sym.end_line));
    let out = edges_out(c, view, &id)?;
    let incoming = edges_in(c, view, &id)?;
    let callees: Vec<&str> = out.iter().filter(|e| e.0 == "calls").map(|e| e.1.as_str()).collect();
    lines.push("calls:".into());
    for other in callees.iter().take(5) {
        lines.push(plain_node_row(typed, c, view, other)?);
    }
    if callees.len() > 5 {
        lines.push(format!("+{} more", callees.len() - 5));
    }
    let callers: Vec<&str> = incoming
        .iter()
        .filter(|e| e.0 == "calls")
        .map(|e| e.1.as_str())
        .collect();
    lines.push("called by:".into());
    for other in callers.iter().take(5) {
        lines.push(plain_node_row(typed, c, view, other)?);
    }
    if callers.len() > 5 {
        lines.push(format!("+{} more", callers.len() - 5));
    }
    let types: Vec<&str> = out
        .iter()
        .filter(|e| e.0 == "uses-type")
        .map(|e| e.1.as_str())
        .collect();
    lines.push("types it uses:".into());
    for other in &types {
        lines.push(plain_node_row(typed, c, view, other)?);
    }
    let mut targets: HashSet<String> = HashSet::new();
    targets.insert(id.clone());
    let test_ids = test_callers(c, view, &targets)?;
    lines.push("tests:".into());
    for t in &test_ids {
        lines.push(test_row(typed, c, view, t)?);
    }
    let mut tags: Vec<String> = Vec::new();
    for e in out.iter().filter(|e| e.0 == "tagged") {
        let name = e.1.strip_prefix("tag:").unwrap_or(&e.1).to_string();
        if !tags.contains(&name) {
            tags.push(name);
        }
    }
    for tag in tags_in_file(c, view, &sym.file)? {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    lines.push("tags:".into());
    for tag in &tags {
        lines.push(row(typed, &format!("tag:{tag}"), "tag", None, tag, Vec::new()));
    }
    if let Some((sha, at, subject)) = last_changes(c, &sym.file, 1)?.into_iter().next() {
        lines.push("last change:".into());
        lines.push(row(
            typed,
            &format!("commit:{sha}"),
            "commit",
            Some(at),
            &subject,
            Vec::new(),
        ));
    }
    Ok(lines.join("\n"))
}

fn do_file(
    c: &Connection,
    view: i64,
    typed: bool,
    path_text: &str,
) -> Result<String, String> {
    let trimmed = path_text.trim();
    let bare = trimmed.strip_prefix("f:").unwrap_or(trimmed);
    let path = bare.strip_prefix("./").unwrap_or(bare).to_string();
    let file_id = format!("f:{path}");
    let mut lines = vec![row(typed, &file_id, "file", None, &path, Vec::new())];
    let mut defs = syms_in_file(c, view, &path)?;
    defs.sort_by(|a, b| {
        b.exported
            .cmp(&a.exported)
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });
    lines.push("defines:".into());
    let mut defined_ids: HashSet<String> = HashSet::new();
    for s in &defs {
        defined_ids.insert(s.id.clone());
        lines.push(sym_row(typed, s));
    }
    let out = edges_out(c, view, &file_id)?;
    let incoming = edges_in(c, view, &file_id)?;
    let imports: Vec<&str> = out
        .iter()
        .filter(|e| e.0 == "imports")
        .map(|e| e.1.as_str())
        .collect();
    lines.push("imports:".into());
    for other in &imports {
        lines.push(plain_node_row(typed, c, view, other)?);
    }
    let importers: Vec<&str> = incoming
        .iter()
        .filter(|e| e.0 == "imports")
        .map(|e| e.1.as_str())
        .collect();
    lines.push("imported by:".into());
    for other in &importers {
        lines.push(plain_node_row(typed, c, view, other)?);
    }
    defined_ids.insert(file_id.clone());
    let test_ids = test_callers(c, view, &defined_ids)?;
    lines.push("tests:".into());
    for t in &test_ids {
        lines.push(test_row(typed, c, view, t)?);
    }
    let mut tags: Vec<String> = Vec::new();
    for e in out.iter().filter(|e| e.0 == "tagged") {
        let name = e.1.strip_prefix("tag:").unwrap_or(&e.1).to_string();
        if !tags.contains(&name) {
            tags.push(name);
        }
    }
    for tag in tags_in_file(c, view, &path)? {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    lines.push("tags:".into());
    for tag in &tags {
        lines.push(row(typed, &format!("tag:{tag}"), "tag", None, tag, Vec::new()));
    }
    let changes = last_changes(c, &path, 3)?;
    if !changes.is_empty() {
        lines.push("latest changes:".into());
        for (sha, at, subject) in changes {
            lines.push(row(
                typed,
                &format!("commit:{sha}"),
                "commit",
                Some(at),
                &subject,
                Vec::new(),
            ));
        }
    }
    let mut together: Vec<(String, bool)> = Vec::new();
    for (rel, other, origin) in out.iter().chain(incoming.iter()) {
        if rel == "changes-with" && !together.iter().any(|(id, _)| id == other) {
            together.push((other.clone(), origin != "extracted"));
        }
    }
    if !together.is_empty() {
        lines.push("changes with:".into());
        for (other, inferred) in &together {
            let info = describe_node(c, view, other)?;
            let summary = if *inferred {
                format!("{} (inferred)", info.summary)
            } else {
                info.summary
            };
            lines.push(row(typed, other, &info.kind, None, &summary, Vec::new()));
        }
    }
    Ok(lines.join("\n"))
}

fn do_query(
    c: &Connection,
    view: i64,
    typed: bool,
    topic: &str,
    budget: Option<usize>,
) -> Result<String, String> {
    let topic_lc = topic.to_ascii_lowercase();
    let syms = all_syms(c, view)?;
    let (file_tags, node_tags) = query_tags(c, view)?;
    let links = query_links(c, view)?;
    let mut ranked: Vec<(u8, Sym)> = Vec::with_capacity(syms.len());
    for s in syms {
        let name_lc = s.name.to_ascii_lowercase();
        let qual_lc = s.qualified.to_ascii_lowercase();
        let name_match =
            !topic_lc.is_empty() && (name_lc.contains(&topic_lc) || qual_lc.contains(&topic_lc));
        let tag_match = !topic_lc.is_empty()
            && (file_tags.get(&s.file).is_some_and(|tags| {
                tags.iter().any(|t| t.to_ascii_lowercase().contains(&topic_lc))
            }) || node_tags.get(&s.id).is_some_and(|tags| {
                tags.iter().any(|t| t.to_ascii_lowercase().contains(&topic_lc))
            }));
        let score = if name_match {
            0u8
        } else if tag_match {
            1u8
        } else {
            2u8
        };
        ranked.push((score, s));
    }
    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| {
                b.1.rank
                    .partial_cmp(&a.1.rank)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    let budget = budget.unwrap_or(600).clamp(100, 2_000);
    let total = ranked.len();
    let mut lines: Vec<String> = Vec::new();
    let mut shown = 0usize;
    for (_, s) in &ranked {
        let row_links = links.get(&s.id).cloned().unwrap_or_default();
        lines.push(row(typed, &s.id, &s.kind, None, &sym_summary(s), row_links));
        let left = total - (shown + 1);
        let candidate = format!("{}\n{left} left out", lines.join("\n"));
        if tokens::count(&candidate) > budget {
            lines.pop();
            break;
        }
        shown += 1;
    }
    let left = total - shown;
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&format!("{left} left out"));
    Ok(out)
}

fn do_hubs(c: &Connection, view: i64, typed: bool, by: &str) -> Result<String, String> {
    let mut stmt = c
        .prepare("SELECT caller, callee FROM edges WHERE view = ?1 ORDER BY caller, callee")
        .map_err(err)?;
    let rows = stmt
        .query_map(params![view], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(err)?;
    let mut counts: Counts = HashMap::new();
    for (caller, callee) in rows {
        match by {
            "in" => *counts.entry(callee).or_default() += 1,
            "out" => *counts.entry(caller).or_default() += 1,
            "total" => {
                *counts.entry(caller).or_default() += 1;
                *counts.entry(callee).or_default() += 1;
            }
            _ => return Err("`by` is in, out or total".into()),
        }
    }
    let mut top: Vec<(usize, String)> = counts.into_iter().map(|(id, n)| (n, id)).collect();
    top.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    top.truncate(15);
    if top.is_empty() {
        return Ok("no edges".into());
    }
    let mut lines = Vec::new();
    for (count, id) in top {
        let info = describe_node(c, view, &id)?;
        let summary = format!("{count} {by} {}", info.summary);
        lines.push(row(typed, &id, &info.kind, None, &summary, Vec::new()));
    }
    Ok(lines.join("\n"))
}

// [SOT:code:graph-verbs] The shortest chain of edges from one thing to another.
pub(super) fn path(index: &CodeIndex, from: &str, to: &str) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let (from, to) = (from.to_string(), to.to_string());
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_path(c, view, typed, &from, &to))
        })
        .map_err(err)?
}

// [SOT:code:affected] What reaches one thing backwards, then the tests to run.
pub(super) fn affected(index: &CodeIndex, thing: &str) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let thing = thing.to_string();
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_affected(c, view, typed, &thing))
        })
        .map_err(err)?
}

pub(super) fn explain(index: &CodeIndex, symbol: &str) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let symbol = symbol.to_string();
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_explain(c, view, typed, &symbol))
        })
        .map_err(err)?
}

pub(super) fn file(index: &CodeIndex, path: &str) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let path = path.to_string();
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_file(c, view, typed, &path))
        })
        .map_err(err)?
}

pub(super) fn query(index: &CodeIndex, topic: &str, budget: Option<usize>) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let topic = topic.to_string();
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_query(c, view, typed, &topic, budget))
        })
        .map_err(err)?
}

/// `by` is `in`, `out` or `total`.
pub(super) fn hubs(index: &CodeIndex, by: &str) -> Result<String, String> {
    let (view, typed) = (index.view(), index.typed_ids());
    let by = by.to_string();
    index
        .db()
        .read(move |c| -> teff_store::Result<Result<String, String>> {
            Ok(do_hubs(c, view, typed, &by))
        })
        .map_err(err)?
}
