//! The five operations of the `code` tool, as plain functions over the index.

use std::sync::Arc;

use crate::index::{CodeIndex, Symbol, SymbolId, shown, strip};
use crate::links::{HeadLink, Rec, header};
use crate::tokens;
use crate::tools::SearchFilter;

pub(crate) const DEFAULT_BUDGET: usize = 1_500;
pub(crate) const MIN_BUDGET: usize = 100;
pub(crate) const MAX_BUDGET: usize = 8_000;
pub(crate) const DEFAULT_LIMIT: usize = 20;
pub(crate) const MAX_LIMIT: usize = 100;

const LOWER_BOUND: &str = "[lower bound: calls through strings, unknown receivers and most cross-file calls are not seen]";

type Predicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Takes a filter prefix (`sot:AUTH`) off `text`: the rest and the predicate over files.
fn take_filter(filters: &[Arc<dyn SearchFilter>], text: &str) -> (String, Option<Predicate>) {
    for f in filters {
        if let Some((rest, pred)) = f.take(text) {
            return (rest, Some(pred));
        }
    }
    (text.to_string(), None)
}

/// True when a filter owns the prefix of `text` (the path is then not a folder).
pub(crate) fn filtered(filters: &[Arc<dyn SearchFilter>], text: &str) -> bool {
    filters.iter().any(|f| f.take(text).is_some())
}

fn err<E: std::fmt::Display>(e: E) -> String {
    format!("code index error: {e}")
}

/// A symbol row: the header line with its signature and its file lines as the first link.
fn symbol_line(s: &Symbol, typed: bool) -> String {
    let rec = Rec {
        id: shown(&s.id, typed),
        kind: "symbol".into(),
        at: None,
        summary: s.signature.clone(),
        links: vec![HeadLink {
            rel: None,
            id: format!("f:{}:{}-{}", s.file, s.start_line, s.end_line),
            inferred: false,
        }],
        stale: false,
    };
    header(&rec)
}

pub(crate) fn map(
    index: &CodeIndex,
    path: Option<&str>,
    budget: Option<usize>,
    filters: &[Arc<dyn SearchFilter>],
) -> Result<String, String> {
    let budget = budget
        .unwrap_or(DEFAULT_BUDGET)
        .clamp(MIN_BUDGET, MAX_BUDGET);
    let (scope, pred) = match path {
        Some(p) => {
            let (rest, pred) = take_filter(filters, p);
            let rest = rest.trim().to_string();
            (if rest.is_empty() { None } else { Some(rest) }, pred)
        }
        None => (None, None),
    };
    let (text, shown, total, used) = match pred {
        None => {
            let m = index.map(scope.as_deref(), budget).map_err(err)?;
            (m.text, m.shown, m.total, m.tokens)
        }
        Some(pred) => filtered_map(index, scope.as_deref(), budget, &*pred, index.typed_ids())?,
    };
    if total == 0 {
        return Ok("no symbols".into());
    }
    Ok(format!(
        "{text}\n[{shown} of {total} symbols, {used} tokens]"
    ))
}

/// The map over the symbols whose file passes `pred`, ranked and fitted as `CodeIndex::map`
/// does (the index offers no predicate, so the ranked symbols are taken whole and cut here).
fn filtered_map(
    index: &CodeIndex,
    scope: Option<&str>,
    budget: usize,
    pred: &(dyn Fn(&str) -> bool + Send + Sync),
    typed: bool,
) -> Result<(String, usize, usize, usize), String> {
    // An empty query matches every symbol; `find` returns them ranked, highest first.
    let mut all = index.find("", usize::MAX).map_err(err)?;
    if let Some(scope) = scope {
        let prefix = scope.trim_end_matches('/');
        all.retain(|s| s.file == prefix || s.file.starts_with(&format!("{prefix}/")));
    }
    all.retain(|s| pred(&s.file));
    let total = all.len();
    let (mut lo, mut hi) = (0usize, total);
    let mut best = (0usize, String::new());
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let text = layout(&all[..mid], typed);
        if tokens::count(&text) <= budget {
            best = (mid, text);
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    let used = tokens::count(&best.1);
    Ok((best.1, best.0, total, used))
}

/// The same layout as the index's map: files in order, symbols in line order beneath.
fn layout(selected: &[Symbol], typed: bool) -> String {
    let mut files: Vec<&str> = selected.iter().map(|s| s.file.as_str()).collect();
    files.sort();
    files.dedup();
    let mut lines = Vec::new();
    for file in files {
        let mut in_file: Vec<&Symbol> = selected.iter().filter(|s| s.file == file).collect();
        in_file.sort_by(|a, b| (a.start_line, &a.id.0).cmp(&(b.start_line, &b.id.0)));
        lines.push(file.to_string());
        for s in in_file {
            lines.push(format!(
                "  {}  {} {}  {}-{}",
                shown(&s.id, typed),
                if s.exported { '*' } else { ' ' },
                s.signature,
                s.start_line,
                s.end_line
            ));
        }
    }
    lines.join("\n")
}

pub(crate) fn find(
    index: &CodeIndex,
    query: &str,
    limit: Option<usize>,
    filters: &[Arc<dyn SearchFilter>],
) -> Result<String, String> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let (query, pred) = take_filter(filters, query);
    let query = query.trim();
    let found = match pred {
        None => index.find(query, limit).map_err(err)?,
        Some(pred) => {
            let mut v = index.find(query, usize::MAX).map_err(err)?;
            v.retain(|s| pred(&s.file));
            v.truncate(limit);
            v
        }
    };
    Ok(lines_or_none(&found, None, index.typed_ids()))
}

pub(crate) fn show(index: &CodeIndex, id: &str) -> Result<String, String> {
    let asked = id;
    let id = SymbolId(strip(id).to_string());
    let Some(sym) = index.symbol(&id).map_err(err)? else {
        return Err(unknown(asked));
    };
    let source = index.source(&id).map_err(err)?.unwrap_or_default();
    let mut out = symbol_line(&sym, index.typed_ids());
    if source.is_empty() {
        out.push_str("\n[no source: the file changed since it was indexed]");
    }
    for (i, line) in source.lines().enumerate() {
        out.push_str(&format!("\n{}\t{line}", sym.start_line as usize + i));
    }
    Ok(out)
}

pub(crate) fn callers(index: &CodeIndex, id: &str) -> Result<String, String> {
    related(index, id, |i, id| i.callers(id))
}

pub(crate) fn callees(index: &CodeIndex, id: &str) -> Result<String, String> {
    related(index, id, |i, id| i.callees(id))
}

fn related(
    index: &CodeIndex,
    id: &str,
    list: impl FnOnce(&CodeIndex, &SymbolId) -> crate::index::Result<Vec<Symbol>>,
) -> Result<String, String> {
    let asked = id;
    let id = SymbolId(strip(id).to_string());
    if index.symbol(&id).map_err(err)?.is_none() {
        return Err(unknown(asked));
    }
    let found = list(index, &id).map_err(err)?;
    Ok(lines_or_none(&found, Some(LOWER_BOUND), index.typed_ids()))
}

fn lines_or_none(found: &[Symbol], note: Option<&str>, typed: bool) -> String {
    if found.is_empty() {
        return "no symbols".into();
    }
    let mut out = found
        .iter()
        .map(|s| symbol_line(s, typed))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(note) = note {
        out.push('\n');
        out.push_str(note);
    }
    out
}

fn unknown(id: &str) -> String {
    format!("unknown symbol id {id}; use code find")
}
