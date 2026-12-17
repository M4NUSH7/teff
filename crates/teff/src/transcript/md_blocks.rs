//! Markdown text in block mode: source and fence headers become blocks, laid out per frame (43-08).

#![allow(dead_code, reason = "the block layout of phase 43 calls `lines` and `header_lines`")]

use teff_core::protocol::TextKind;

use super::{
    Builder, CodeFence, DEFAULT_WIDTH, Lang, Line, LineKind, MarkdownStream, Span, Style, closing, fence_start,
    markdown_lines, may_close, text_index,
};
use unicode_width::UnicodeWidthStr;

use crate::tui::block::{Block, Gutter};
use crate::tui::highlight::Stream;
use crate::tui::{markdown, parts};

/// The rows of markdown `src` at `width`, each a `Line` of `kind`.
pub fn lines(src: &str, kind: LineKind, width: u16) -> Vec<Line> {
    markdown_lines(src, kind, width)
}

/// The rows of markdown `src` for the full screen: tables are aligned columns under a rule, all else as `lines`.
pub fn block_lines(src: &str, kind: LineKind, width: u16) -> Vec<Line> {
    let rows: Vec<&str> = src.lines().collect();
    let fenced = fenced_rows(&rows);
    if !(0..rows.len()).any(|at| table_end(&rows, &fenced, at).is_some()) {
        return lines(src, kind, width);
    }
    let mut segments: Vec<Vec<Line>> = Vec::new();
    let mut text = String::new();
    let mut at = 0;
    while at < rows.len() {
        if let Some(end) = table_end(&rows, &fenced, at) {
            if !text.trim().is_empty() {
                segments.push(lines(&text, kind, width));
            }
            text.clear();
            segments.push(table_lines(&rows[at..end], kind, width));
            at = end;
        } else {
            text.push_str(rows[at]);
            text.push('\n');
            at += 1;
        }
    }
    if !text.trim().is_empty() {
        segments.push(lines(&text, kind, width));
    }
    let mut out = Vec::new();
    for (i, segment) in segments.into_iter().filter(|s| !s.is_empty()).enumerate() {
        if i > 0 {
            out.push(Line::new(kind, Vec::new()));
        }
        out.extend(segment);
    }
    out
}

/// Per row: true for a fence row and every row inside a fenced code block (``` or ~~~, closed by the same fence).
fn fenced_rows(rows: &[&str]) -> Vec<bool> {
    let mut open: Option<(char, usize)> = None;
    rows.iter()
        .map(|row| {
            let trimmed = row.trim_start();
            let fence = trimmed.chars().next().filter(|c| matches!(c, '`' | '~')).map(|c| (c, trimmed.chars().take_while(|x| *x == c).count()));
            match (open, fence) {
                (None, Some((c, n))) if n >= 3 => {
                    open = Some((c, n));
                    true
                }
                (Some((c, n)), Some((d, m))) if c == d && m >= n => {
                    open = None;
                    true
                }
                (Some(_), _) => true,
                _ => false,
            }
        })
        .collect()
}

/// Where the table that starts at row `at` ends (a head, a rule of dashes, then rows), or none.
fn table_end(rows: &[&str], fenced: &[bool], at: usize) -> Option<usize> {
    if fenced[at] || !rows[at].trim_start().starts_with('|') || !rows.get(at + 1).copied().is_some_and(is_rule) {
        return None;
    }
    let mut end = at + 2;
    while end < rows.len() && rows[end].trim_start().starts_with('|') {
        end += 1;
    }
    Some(end)
}

fn is_rule(row: &str) -> bool {
    let row = row.trim();
    row.starts_with('|') && row.contains('-') && row.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(|c| c.trim().replace('`', "").replace("**", "")).collect()
}

/// Narrows the widest columns one column at a time until they fit `room`, keeping 6 columns, then 1.
fn shrink(cols: &mut [usize], room: usize) {
    for floor in [6usize, 1] {
        while cols.iter().sum::<usize>() > room {
            let Some(i) = (0..cols.len()).filter(|&i| cols[i] > floor).max_by_key(|&i| cols[i]) else {
                break;
            };
            cols[i] -= 1;
        }
    }
}

// [SOT:tui:table-rows] a markdown table as aligned columns, a rule under the head, cells that wrap
/// The rows of a table (`rows` hold the head, the rule of dashes and the body) in columns of at most `width`.
fn table_lines(rows: &[&str], kind: LineKind, width: u16) -> Vec<Line> {
    const GAP: usize = 2;
    let width = usize::from(width);
    let mut grid: Vec<Vec<String>> = rows
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 1)
        .map(|(_, row)| cells(row))
        .collect();
    let n = grid.iter().map(Vec::len).max().unwrap_or(0);
    for row in &mut grid {
        row.resize(n, String::new());
    }
    let gaps = GAP * n.saturating_sub(1);
    let mut cols: Vec<usize> = (0..n)
        .map(|c| grid.iter().map(|r| UnicodeWidthStr::width(r[c].as_str())).max().unwrap_or(0))
        .collect();
    shrink(&mut cols, width.saturating_sub(gaps));
    let total = cols.iter().sum::<usize>() + gaps;
    let mut out = Vec::new();
    for (ri, row) in grid.iter().enumerate() {
        let wrapped: Vec<Vec<String>> = row
            .iter()
            .zip(&cols)
            .map(|(text, w)| parts::wrap_at(text, (*w).max(1)))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for i in 0..height {
            let mut spans = Vec::new();
            for (c, w) in cols.iter().enumerate() {
                let text = wrapped[c].get(i).map_or("", String::as_str);
                spans.push(Span::new(text, if ri == 0 { Style::Bold } else { Style::Plain }));
                if c + 1 < n {
                    spans.push(Span::plain(" ".repeat(w.saturating_sub(UnicodeWidthStr::width(text)) + GAP)));
                }
            }
            out.push(Line::new(kind, spans));
        }
        if ri == 0 {
            out.push(Line::new(
                kind,
                vec![Span::new("\u{2500}".repeat(total.min(width)), Style::Faint)],
            ));
        }
    }
    out
}

/// The language and the file of a fence info string, or none when it names neither.
pub fn header_parts(info: &str) -> Option<(String, Option<String>)> {
    let mut words = info.split_whitespace();
    let first = words.next().unwrap_or("");
    let (lang, file) = match first.split_once(':') {
        Some((lang, file)) if !file.is_empty() => (lang.to_ascii_lowercase(), Some(file.to_owned())),
        _ => (
            first.to_ascii_lowercase(),
            words.next().filter(|w| w.contains(['.', '/', '\\'])).map(str::to_owned),
        ),
    };
    if lang.is_empty() && file.is_none() {
        None
    } else {
        Some((lang, file))
    }
}

/// The one header row of a code fence (info string at the left, language at the right edge), or none.
pub fn header_lines(info: &str, width: u16) -> Vec<Line> {
    markdown::code_header(info, width)
        .map(|spans| Line::new(LineKind::Finding, spans))
        .into_iter()
        .collect()
}

impl Builder {
    // [SOT:tui:md-blocks] block-mode body of `Builder::text` for findings and questions
    pub fn md_text(&mut self, kind: TextKind, text: &str, done: bool) -> Vec<Line> {
        let i = text_index(kind);
        self.last = if done { None } else { Some(i) };
        let pieces = self.streams[i].push_pieces(text, done);
        if done {
            self.streams[i] = MarkdownStream::default();
        }
        let kind = if i == 0 {
            LineKind::Finding
        } else {
            LineKind::Question
        };
        let sink = self.sink();
        let mut sink = sink.borrow_mut();
        pieces
            .into_iter()
            .map(|piece| match piece {
                Piece::Row(spans) => Line::new(kind, spans),
                Piece::Prose(src) => sink.put(kind, Block::Markdown { src, kind, gutter: Gutter::None }),
                Piece::Header(info) => sink.put(kind, Block::CodeHeader { info, gutter: Gutter::None }),
            })
            .collect()
    }
}

/// One unit of streamed markdown that holds no width.
enum Piece {
    /// A highlighted code row or a blank gap row.
    Row(Vec<Span>),
    /// The source of a finished paragraph.
    Prose(String),
    /// The info string of a fence that has a header row.
    Header(String),
}

fn code_row(line: Vec<Span>) -> Piece {
    Piece::Row(markdown::code_line(line))
}

/// The twins of `push`, `line` and `prose`: keep them in step with the inline methods.
impl MarkdownStream {
    fn begin_pieces(&mut self, out: &mut Vec<Piece>) {
        let mut gap = Vec::new();
        self.begin(&mut gap);
        out.extend(gap.into_iter().map(Piece::Row));
    }

    fn prose_pieces(&mut self, out: &mut Vec<Piece>) {
        let source = std::mem::take(&mut self.prose);
        // Whether prose renders to any row does not depend on the width.
        if !markdown::render_at(&source, DEFAULT_WIDTH).is_empty() {
            self.begin_pieces(out);
            out.push(Piece::Prose(source));
        }
    }

    fn line_pieces(&mut self, line: &str, out: &mut Vec<Piece>) {
        if let Some(mut fence) = self.fence.take() {
            if closing(line, &fence) {
                if let Some(last) = fence.stream.and_then(Stream::finish) {
                    out.push(code_row(last));
                }
            } else {
                if !fence.started {
                    self.begin_pieces(out);
                    fence.started = true;
                }
                if let Some(stream) = &mut fence.stream {
                    out.extend(stream.push(&line[fence.fed..]).into_iter().map(code_row));
                } else {
                    let text = line.strip_suffix('\n').unwrap_or(line);
                    let text = text.strip_suffix('\r').unwrap_or(text);
                    out.push(code_row(if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![Span::new(text, Style::CodeText)]
                    }));
                }
                fence.fed = 0;
                self.fence = Some(fence);
            }
        } else if let Some((marker, count, info)) = fence_start(line) {
            self.prose_pieces(out);
            // Whether a fence has a header does not depend on the width.
            let started = markdown::code_header(info, 0).is_some();
            if started {
                self.begin_pieces(out);
                out.push(Piece::Header(info.to_owned()));
            }
            self.fence = Some(CodeFence {
                marker,
                count,
                stream: Lang::from_info(info).map(Stream::new),
                fed: 0,
                started,
            });
        } else if line.trim().is_empty() {
            self.prose_pieces(out);
        } else {
            self.prose.push_str(line);
        }
    }

    fn push_pieces(&mut self, delta: &str, done: bool) -> Vec<Piece> {
        let mut out = Vec::new();
        for part in delta.split_inclusive('\n') {
            self.pending.push_str(part);
            if part.ends_with('\n') {
                let line = std::mem::take(&mut self.pending);
                self.line_pieces(&line, &mut out);
            }
        }
        if done {
            if !self.pending.is_empty() {
                let mut line = std::mem::take(&mut self.pending);
                // The final source line has no newline. Stream::finish owns that line.
                if self
                    .fence
                    .as_ref()
                    .is_some_and(|fence| !closing(&line, fence))
                {
                    let mut fence = self.fence.take().expect("open fence");
                    if !fence.started {
                        self.begin_pieces(&mut out);
                        fence.started = true;
                    }
                    if let Some(stream) = &mut fence.stream {
                        out.extend(stream.push(&line[fence.fed..]).into_iter().map(code_row));
                    } else {
                        out.push(code_row(vec![Span::new(std::mem::take(&mut line), Style::CodeText)]));
                    }
                    self.fence = Some(fence);
                } else {
                    self.line_pieces(&line, &mut out);
                }
            }
            if let Some(fence) = self.fence.take()
                && let Some(last) = fence.stream.and_then(Stream::finish)
            {
                out.push(code_row(last));
            }
            self.prose_pieces(&mut out);
        } else if let Some(fence) = &mut self.fence
            && !may_close(&self.pending, fence)
        {
            if let Some(stream) = &mut fence.stream {
                out.extend(stream.push(&self.pending[fence.fed..]).into_iter().map(code_row));
            }
            fence.fed = self.pending.len();
        }
        out
    }
}
