//! `!` shell runs and section rules in block mode: text in the block, the rule to the frame's width (43-10).

#![allow(dead_code, reason = "the layout of the full-frame screen reads these rows")]

use teff_core::protocol::TextKind;

use super::{Builder, Line, LineKind, Span, Style, text_index};
use crate::tui::block::Block;

/// A `!` run taken apart for the layout: the command, the line that ends it (none while it runs) and the output rows.
pub struct ShellRun {
    pub command: Option<String>,
    pub end: Option<String>,
    pub output: Vec<Line>,
}

// [SOT:tui:shell-run] a `!` run as command, end and output, so the layout puts the code on the first row
/// The parts of a `!` run (`hidden` for a masked one).
pub fn shell_run(text: &str, hidden: bool) -> ShellRun {
    let body: Vec<&str> = text.trim_end().lines().collect();
    let command = body.first().is_some_and(|l| l.starts_with("! "));
    let end = command && body.get(1).is_some_and(|l| l.starts_with("exit ") || l.starts_with("timed out"));
    let skip = usize::from(command) + usize::from(end);
    let mut output: Vec<Line> = body
        .iter()
        .skip(skip)
        .map(|row| Line::new(LineKind::Finding, vec![Span::plain(*row)]))
        .collect();
    if hidden {
        output.push(Line::new(
            LineKind::Finding,
            vec![Span::new(teff_core::user_shell::HIDDEN, Style::Shell)],
        ));
    }
    ShellRun {
        command: if command { Some(body[0][2..].to_owned()) } else { None },
        end: if end { Some(body[1].to_owned()) } else { None },
        output,
    }
}

/// A `!` run (`hidden` for a masked one) as rows ruled to `width`.
pub fn shell_rows(text: &str, hidden: bool, width: u16) -> Vec<Line> {
    // the full-screen block draws its own bar and padding; the rule belongs to the inline rows
    super::shell_lines(text, width, hidden).into_iter().skip(1).collect()
}

/// A section title and its rule, to `width`.
pub fn section_rows(title: &str, width: u16) -> Vec<Line> {
    vec![super::section_line(title, width)]
}

impl Builder {
    // [SOT:tui:shell-blocks] block-mode body of the buffered branch of `Builder::text` for shell and section text
    pub fn shell_text(&mut self, kind: TextKind, text: &str, done: bool) -> Vec<Line> {
        let i = text_index(kind);
        self.bufs[i].push_str(text);
        self.last = Some(i);
        if !done {
            return Vec::new();
        }
        self.last = None;
        let block = std::mem::take(&mut self.bufs[i]);
        if block.trim().is_empty() {
            return Vec::new();
        }
        let Some(sink) = &self.sink else {
            return Vec::new();
        };
        let entry = match kind {
            TextKind::ShellMasked => Block::Shell { text: block, hidden: true },
            TextKind::Section => Block::Section { title: block.trim().to_string() },
            _ => Block::Shell { text: block, hidden: false },
        };
        let mut sink = sink.borrow_mut();
        vec![sink.put(LineKind::Section, entry)]
    }
}
