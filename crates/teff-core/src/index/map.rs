//! Budget-fitted map rendering.

use crate::tokens;

use super::{MapRender, Symbol};

/// The best symbols of the scope (rank, then id; enough for the budget) and how many the scope holds.
pub(crate) fn render(
    ordered: &[Symbol],
    total: usize,
    budget_tokens: usize,
    typed: bool,
) -> MapRender {
    if budget_tokens == 0 || ordered.is_empty() {
        return MapRender {
            text: String::new(),
            shown: 0,
            total,
            tokens: 0,
        };
    }
    let (shown, text) = largest(ordered, budget_tokens, typed);
    let tokens = tokens::count(&text);
    MapRender {
        text,
        shown,
        total,
        tokens,
    }
}

fn largest(ordered: &[Symbol], budget: usize, typed: bool) -> (usize, String) {
    let mut best_k = 0;
    let mut best = String::new();
    let mut lo = 0usize;
    let mut hi = ordered.len();
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let text = layout(&ordered[..mid], typed);
        if tokens::count(&text) <= budget {
            best_k = mid;
            best = text;
            if mid == ordered.len() {
                break;
            }
            lo = mid.saturating_add(1);
            if lo > hi {
                break;
            }
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    (best_k, best)
}

fn layout(selected: &[Symbol], typed: bool) -> String {
    if selected.is_empty() {
        return String::new();
    }
    let mut files: Vec<String> = selected.iter().map(|s| s.file.clone()).collect();
    files.sort();
    files.dedup();
    let mut lines = Vec::new();
    for file in files {
        let mut in_file: Vec<&Symbol> = selected.iter().filter(|s| s.file == file).collect();
        in_file.sort_by_key(|s| (s.start_line, s.id.0.clone()));
        lines.push(file);
        for s in in_file {
            let star = if s.exported { "*" } else { " " };
            lines.push(format!(
                "  {}  {star} {}  {}-{}",
                super::ids::shown(&s.id, typed),
                s.signature,
                s.start_line,
                s.end_line
            ));
        }
    }
    lines.join("\n")
}
