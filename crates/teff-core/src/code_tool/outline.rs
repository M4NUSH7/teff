//! The outline read shaper: a large indexed file's first whole read becomes its symbols.

use crate::index::{CodeIndex, Symbol, shown};
use crate::tool::ToolCx;
use crate::tools::ReadShaper;

/// Files shorter than this are read whole.
pub const MIN_LINES: usize = 200;

/// Replaces the first whole-file read of an indexed file of [`MIN_LINES`] lines or more with
/// its outline. The read tool applies the half-size rule and the second-read / pointer rules.
pub struct Outline;

impl ReadShaper for Outline {
    fn shape(&self, rel: &str, content: &str, cx: &ToolCx) -> Option<String> {
        shape_file(cx.index.as_deref()?, rel, content)
    }
}

/// The outline of `rel` when the file qualifies, `None` otherwise (not indexed, under
/// [`MIN_LINES`] lines, or no symbols: a file without symbols has nothing to outline).
pub fn shape_file(index: &CodeIndex, rel: &str, content: &str) -> Option<String> {
    let lines = content.lines().count();
    if lines < MIN_LINES || !index.is_indexed(rel).ok()? {
        return None;
    }
    let symbols = index.file_symbols(rel).ok()?;
    if symbols.is_empty() {
        return None;
    }
    Some(outline_typed(rel, lines, &symbols, index.typed_ids()))
}

/// The outline text: a header, then one line per symbol in line order.
pub fn outline(path: &str, lines: usize, symbols: &[Symbol]) -> String {
    outline_typed(path, lines, symbols, false)
}

fn outline_typed(path: &str, lines: usize, symbols: &[Symbol], typed: bool) -> String {
    let mut ordered: Vec<&Symbol> = symbols.iter().collect();
    ordered.sort_by(|a, b| (a.start_line, &a.id.0).cmp(&(b.start_line, &b.id.0)));
    let mut out = format!(
        "[outline of {path}, {lines} lines; read again for the full text, or code show <id>]"
    );
    for s in ordered {
        out.push('\n');
        out.push_str(&format!(
            "{}  {}  {}  {}-{}",
            shown(&s.id, typed),
            if s.exported { '*' } else { ' ' },
            one_line(&s.signature),
            s.start_line,
            s.end_line
        ));
    }
    out
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
