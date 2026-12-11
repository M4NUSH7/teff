//! Markdown text in block mode: source and fence headers become blocks, laid out per frame (43-08).

#![allow(dead_code, reason = "the block layout of phase 43 calls `lines` and `header_lines`")]

use teff_core::protocol::TextKind;

use super::{
    Builder, CodeFence, DEFAULT_WIDTH, Lang, Line, LineKind, MarkdownStream, Span, Style, closing, fence_start,
    markdown_lines, may_close, text_index,
};
use crate::tui::block::{Block, Gutter};
use crate::tui::highlight::Stream;
use crate::tui::markdown;

/// The rows of markdown `src` at `width`, each a `Line` of `kind`.
pub fn lines(src: &str, kind: LineKind, width: u16) -> Vec<Line> {
    markdown_lines(src, kind, width)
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
