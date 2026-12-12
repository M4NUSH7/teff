//! The collapsing search shaper: hits inside indexed symbols become one line per symbol.

use std::collections::HashMap;

use crate::index::{CodeIndex, Symbol, SymbolId, shown};
use crate::tool::ToolCx;
use crate::tools::{Hit, SearchShaper};

/// Fewer hits than this are shown raw.
pub const MIN_HITS: usize = 5;

/// Collapses a first search; the same search again gives raw lines (`nth >= 2`).
pub struct Collapse;

impl SearchShaper for Collapse {
    fn shape(&self, hits: &[Hit], nth: u32, cx: &ToolCx) -> Option<String> {
        if nth >= 2 {
            return None;
        }
        collapse(hits, cx.index.as_deref()?)
    }
}

/// The collapsed text, or `None` when there are fewer than [`MIN_HITS`] hits or fewer than
/// half of them lie inside an indexed symbol. The innermost symbol containing a hit owns it.
pub fn collapse(hits: &[Hit], index: &CodeIndex) -> Option<String> {
    if hits.len() < MIN_HITS {
        return None;
    }
    let mut by_file: HashMap<&str, Vec<Symbol>> = HashMap::new();
    for h in hits {
        if !by_file.contains_key(h.path.as_str()) {
            by_file.insert(&h.path, index.file_symbols(&h.path).ok()?);
        }
    }

    struct Group {
        file: String,
        first: u32,
        id: String,
        signature: String,
        count: usize,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut slot: HashMap<String, usize> = HashMap::new();
    let mut outside: Vec<&Hit> = Vec::new();
    let mut inside = 0usize;
    for h in hits {
        match innermost(&by_file[h.path.as_str()], h.line) {
            Some(s) => {
                inside += 1;
                let at = *slot.entry(s.id.0.clone()).or_insert_with(|| {
                    groups.push(Group {
                        file: s.file.clone(),
                        first: h.line,
                        id: s.id.0.clone(),
                        signature: s.signature.split_whitespace().collect::<Vec<_>>().join(" "),
                        count: 0,
                    });
                    groups.len() - 1
                });
                groups[at].count += 1;
                groups[at].first = groups[at].first.min(h.line);
            }
            None => outside.push(h),
        }
    }
    if inside * 2 < hits.len() {
        return None;
    }
    groups.sort_by(|a, b| (&a.file, a.first, &a.id).cmp(&(&b.file, b.first, &b.id)));

    let typed = index.typed_ids();
    let mut lines: Vec<String> = groups
        .iter()
        .map(|g| {
            format!(
                "{}:{}  {}  {}  ({} hits)",
                g.file,
                g.first,
                shown(&SymbolId(g.id.clone()), typed),
                g.signature,
                g.count
            )
        })
        .collect();
    lines.extend(
        outside
            .iter()
            .map(|h| format!("{}:{}: {}", h.path, h.line, h.text)),
    );
    lines.push(format!(
        "[{inside} hits collapsed to {} symbols; search again for raw lines]",
        groups.len()
    ));
    Some(lines.join("\n"))
}

/// The smallest symbol whose line range holds `line` (ties by id), as `symbol_at` picks it.
fn innermost(symbols: &[Symbol], line: u32) -> Option<&Symbol> {
    symbols
        .iter()
        .filter(|s| s.start_line <= line && line <= s.end_line)
        .min_by(|a, b| {
            (a.end_line - a.start_line, &a.id.0).cmp(&(b.end_line - b.start_line, &b.id.0))
        })
}
