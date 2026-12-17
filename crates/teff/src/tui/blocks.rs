//! The transcript of the full-frame screen as a store of blocks, laid out per width (43-01).

#![allow(dead_code, reason = "the cache counters are read by the frozen test only")]

use ratatui::style::Style as RStyle;
use ratatui::text::{Line as RLine, Span as RSpan};

use super::block::{Block, Gutter, SinkRef};
use super::theme::{self, Depth, Token};
use super::view;
use super::{orb, palette};
use crate::transcript::{Line, Span, Style, diff_blocks, intro_blocks, md_blocks, shell_blocks};

/// The widths whose rows the store keeps before dropping the least recently used one.
const MAX_WIDTHS: usize = 4;

/// Columns before every text of the conversation; the markers stand in them.
pub const GUTTER: u16 = 3;

/// The widest prose, agent and tool row, the gutter included.
const MAX_TEXT: usize = 104;

fn span_blank(span: &Span) -> bool {
    span.text.trim().is_empty()
}

fn line_is_blank(line: &Line) -> bool {
    line.spans.iter().all(span_blank)
}

fn trim_blank_lines(lines: &mut Vec<Line>) {
    let Some(start) = lines.iter().position(|l| !line_is_blank(l)) else {
        lines.clear();
        return;
    };
    let end = lines
        .iter()
        .rposition(|l| !line_is_blank(l))
        .map_or(start + 1, |i| i + 1);
    lines.truncate(end);
    lines.drain(..start);
}

fn token_fg(token: Token, depth: Depth) -> RStyle {
    match theme::color_at(token, depth, true) {
        Some(color) => RStyle::default().fg(color),
        None => RStyle::default(),
    }
}

fn styled_span(span: &Span, depth: Depth) -> RSpan<'static> {
    RSpan::styled(span.text.clone(), palette::style_at(span.style, depth))
}

fn orb_gutter() -> Vec<Span> {
    let mut spans = orb::still();
    spans.push(Span::plain(" "));
    spans
}

fn strip_gutter(text: &str) -> &str {
    let gutter = usize::from(GUTTER);
    let mut used = 0;
    for (i, c) in text.char_indices() {
        if used >= gutter {
            return &text[i..];
        }
        let mut buf = [0u8; 4];
        used += view::width_of(c.encode_utf8(&mut buf));
    }
    ""
}

// [SOT:tui:user-block] rows of a message the user sent, on the raised surface with a bar
/// The rows of a message the user sent, at `width` columns; `agent` names the agent it went to.
pub fn user_rows(text: &str, agent: Option<&str>, width: u16) -> Vec<RLine<'static>> {
    user_rows_at(text, agent, width, theme::depth())
}

/// [`user_rows`] for a colour depth.
pub fn user_rows_at(text: &str, agent: Option<&str>, width: u16, depth: Depth) -> Vec<RLine<'static>> {
    let cols = usize::from(width);
    let gutter = usize::from(GUTTER);
    let raised = palette::surface_at(Token::Raised, depth);
    let add_bg = |style: RStyle| match raised {
        Some(color) => style.bg(color),
        None => style,
    };
    let bar_style = token_fg(if agent.is_some() { Token::Agent } else { Token::Path }, depth);
    let name_style = token_fg(Token::Dim, depth);
    let mut body: Vec<Vec<RSpan<'static>>> = Vec::new();
    if let Some(name) = agent {
        body.push(vec![RSpan::styled(format!("to {name}"), name_style)]);
    }
    let text_width = cols.saturating_sub(gutter);
    for line in text.split('\n') {
        for row in view::wrap(&[Span::plain(line)], text_width) {
            body.push(
                row.into_iter()
                    .map(|s| RSpan::styled(s.text, palette::style_at(s.style, depth)))
                    .collect(),
            );
        }
    }
    let mut rows = Vec::new();
    let padding = |rows: &mut Vec<RLine<'static>>| {
        let fill = " ".repeat(cols);
        rows.push(RLine::from(RSpan::styled(fill, add_bg(RStyle::default()))));
    };
    if raised.is_some() {
        padding(&mut rows);
    }
    for content in body {
        let mut spans: Vec<RSpan<'static>> = vec![
            RSpan::styled("\u{2503}".to_owned(), add_bg(bar_style)),
            RSpan::styled(
                " ".repeat(gutter.saturating_sub(1)),
                add_bg(RStyle::default()),
            ),
        ];
        let mut used = gutter;
        for span in content {
            used += view::width_of(span.content.as_ref());
            spans.push(RSpan::styled(span.content.into_owned(), add_bg(span.style)));
        }
        if raised.is_some() && used < cols {
            spans.push(RSpan::styled(
                " ".repeat(cols - used),
                add_bg(RStyle::default()),
            ));
        }
        rows.push(RLine::from(spans));
    }
    if raised.is_some() {
        padding(&mut rows);
    }
    rows
}

/// The rows of every block at one width.
struct Cached {
    width: u16,
    used: u64,
    blocks: Vec<Vec<RLine<'static>>>,
    rows: Vec<RLine<'static>>,
    last: Option<bool>,
}

impl Cached {
    fn new(width: u16, used: u64) -> Cached {
        Cached {
            width,
            used,
            blocks: Vec::new(),
            rows: Vec::new(),
            last: None,
        }
    }
}

// [SOT:tui:blocks] the blocks of one session and their rows, cached for at most four widths
#[derive(Default)]
pub struct Store {
    blocks: Vec<Block>,
    laid: usize,
    cache: Vec<Cached>,
    tick: u64,
}

impl Store {
    pub fn new() -> Store {
        Store::default()
    }

    /// Adds a block; it is never changed afterwards.
    pub fn push(&mut self, block: Block) {
        self.blocks.push(block);
    }

    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.cache.clear();
    }

    /// True when every block is the welcome or blank lines.
    pub fn only_welcome(&self) -> bool {
        self.blocks.iter().all(|b| match b {
            Block::Welcome(_) => true,
            Block::Lines(lines) => lines.iter().all(line_is_blank),
            _ => false,
        })
    }

    /// Every row of every block at `width`, in order.
    pub fn rows(&mut self, width: u16) -> &[RLine<'static>] {
        &self.ensure(width).rows
    }

    /// The text of each row, the gutter left out and trailing spaces trimmed.
    pub fn plain(&mut self, width: u16) -> Vec<String> {
        self.rows(width)
            .iter()
            .map(|row| {
                let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
                strip_gutter(&text).trim_end().to_owned()
            })
            .collect()
    }

    pub fn count(&mut self, width: u16) -> usize {
        self.rows(width).len()
    }

    /// The index of block `i`'s first row (the row count when `i >= len()`).
    pub fn row_of_block(&mut self, width: u16, i: usize) -> usize {
        self.ensure(width).blocks.iter().take(i).map(Vec::len).sum()
    }

    /// The block that owns `row`.
    pub fn block_of_row(&mut self, width: u16, row: usize) -> Option<usize> {
        let mut start = 0;
        for (i, block) in self.ensure(width).blocks.iter().enumerate() {
            start += block.len();
            if row < start {
                return Some(i);
            }
        }
        None
    }

    /// The blocks in order (frozen test of `ingest`).
    #[cfg(test)]
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Blocks laid out since `new` (cache assertions of the frozen test).
    #[cfg(test)]
    pub fn laid_out(&self) -> usize {
        self.laid
    }

    /// The cache entry of `width`, laying out the blocks it lacks.
    fn ensure(&mut self, width: u16) -> &mut Cached {
        self.tick += 1;
        if let Some(pos) = self.cache.iter().position(|c| c.width == width) {
            let tick = self.tick;
            let cached = &mut self.cache[pos];
            cached.used = tick;
            lay_out(&self.blocks, &mut self.laid, cached);
            return &mut self.cache[pos];
        }
        let tick = self.tick;
        self.cache.push(Cached::new(width, tick));
        if self.cache.len() > MAX_WIDTHS {
            let oldest = self
                .cache
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.used)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cache.remove(oldest);
        }
        let pos = self
            .cache
            .iter()
            .position(|c| c.width == width)
            .unwrap_or(0);
        lay_out(&self.blocks, &mut self.laid, &mut self.cache[pos]);
        &mut self.cache[pos]
    }
}

/// Lays out the blocks `cached` does not have yet and appends their rows.
fn lay_out(blocks: &[Block], laid: &mut usize, cached: &mut Cached) {
    for block in &blocks[cached.blocks.len()..] {
        let tool = is_tool_block(block);
        let mut rows = layout(block, cached.width);
        if rows.is_empty() {
            cached.blocks.push(rows);
            *laid += 1;
            continue;
        }
        if let Some(prev_tool) = cached.last
            && !(prev_tool && tool)
        {
            rows.insert(0, RLine::default());
        }
        cached.rows.extend(rows.iter().cloned());
        cached.last = Some(tool);
        cached.blocks.push(rows);
        *laid += 1;
    }
}

fn line_starts_tool(line: &Line) -> bool {
    line.spans
        .first()
        .is_some_and(|s| s.text.starts_with(['\u{25cf}', '\u{25d0}']))
}

fn is_tool_block(block: &Block) -> bool {
    match block {
        Block::Lines(lines) => lines
            .iter()
            .find(|l| !line_is_blank(l))
            .is_some_and(line_starts_tool),
        _ => false,
    }
}

fn take_marker(line: &Line) -> (Option<Span>, Vec<Span>) {
    let Some(first) = line.spans.first() else {
        return (None, Vec::new());
    };
    let Some(ch) = first.text.chars().next() else {
        return (None, line.spans.clone());
    };
    if ch != '\u{25cf}' && ch != '\u{25d0}' {
        return (None, line.spans.clone());
    }
    let marker = Span::new(ch.to_string(), first.style);
    let rest = &first.text[ch.len_utf8()..];
    let mut spans = Vec::with_capacity(line.spans.len());
    if !rest.is_empty() {
        spans.push(Span::new(rest, first.style));
    }
    spans.extend(line.spans[1..].iter().cloned());
    if let Some(first) = spans.first_mut()
        && first.text.starts_with(' ')
    {
        first.text.remove(0);
    }
    if spans.first().is_some_and(|s| s.text.is_empty()) {
        spans.remove(0);
    }
    (Some(marker), spans)
}

fn wrapped_block_rows(
    lines: &[Line],
    gutter: Gutter,
    content_width: usize,
    depth: Depth,
) -> Vec<RLine<'static>> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let orb_here = matches!(gutter, Gutter::Orb) && i == 0;
        for (j, row) in view::wrap(&line.spans, content_width).into_iter().enumerate() {
            let mut spans: Vec<RSpan<'static>> = Vec::new();
            if orb_here && j == 0 {
                for s in orb_gutter() {
                    spans.push(styled_span(&s, depth));
                }
            } else {
                spans.push(RSpan::raw(" ".repeat(usize::from(GUTTER))));
            }
            spans.extend(row.iter().map(|s| styled_span(s, depth)));
            out.push(RLine::from(spans));
        }
    }
    out
}

fn plain_block_rows(lines: &[Line], content_width: usize, depth: Depth) -> Vec<RLine<'static>> {
    let mut out = Vec::new();
    for line in lines {
        let (marker, content) = take_marker(line);
        for (j, row) in view::wrap(&content, content_width).into_iter().enumerate() {
            let mut spans: Vec<RSpan<'static>> = Vec::new();
            if j == 0 && let Some(marker) = &marker {
                spans.push(RSpan::raw(" "));
                spans.push(styled_span(marker, depth));
                spans.push(RSpan::raw(" "));
            } else {
                spans.push(RSpan::raw(" ".repeat(usize::from(GUTTER))));
            }
            spans.extend(row.iter().map(|s| styled_span(s, depth)));
            out.push(RLine::from(spans));
        }
    }
    out
}

fn shell_block_rows(text: &str, hidden: bool, width: u16, depth: Depth) -> Vec<RLine<'static>> {
    let frame = usize::from(width);
    let gutter = usize::from(GUTTER);
    let max_content = frame.saturating_sub(gutter + 2);
    let mut lines = shell_blocks::shell_rows(text, hidden, width);
    trim_blank_lines(&mut lines);
    let mut rows: Vec<Vec<Span>> = Vec::new();
    for line in &lines {
        rows.extend(view::wrap(&line.spans, max_content));
    }
    if rows.is_empty() {
        return Vec::new();
    }
    let longest = rows
        .iter()
        .map(|r| r.iter().map(|s| view::width_of(&s.text)).sum::<usize>())
        .max()
        .unwrap_or(0);
    let panel_w = (gutter + longest + 2).min(frame);
    let panel = palette::surface_at(Token::Panel, depth);
    let add_bg = |style: RStyle| match panel {
        Some(color) => style.bg(color),
        None => style,
    };
    let bar_style = add_bg(palette::style_at(Style::Shell, depth));
    let mut out = Vec::new();
    if panel.is_some() {
        let fill = " ".repeat(panel_w);
        out.push(RLine::from(RSpan::styled(fill, add_bg(RStyle::default()))));
    }
    for row in &rows {
        let mut spans: Vec<RSpan<'static>> = vec![
            RSpan::styled("\u{2503}".to_owned(), bar_style),
            RSpan::styled(
                " ".repeat(gutter.saturating_sub(1)),
                add_bg(RStyle::default()),
            ),
        ];
        let mut used = gutter;
        for span in row {
            used += view::width_of(&span.text);
            spans.push(RSpan::styled(
                span.text.clone(),
                add_bg(palette::style_at(span.style, depth)),
            ));
        }
        if panel.is_some() && used < panel_w {
            spans.push(RSpan::styled(
                " ".repeat(panel_w - used),
                add_bg(RStyle::default()),
            ));
        }
        out.push(RLine::from(spans));
    }
    if panel.is_some() {
        let fill = " ".repeat(panel_w);
        out.push(RLine::from(RSpan::styled(fill, add_bg(RStyle::default()))));
    }
    out
}

// [SOT:tui:layout] a pure function of the block and the width of the frame being drawn
pub fn layout(block: &Block, width: u16) -> Vec<RLine<'static>> {
    let depth = theme::depth();
    let frame = usize::from(width);
    let cap = |full: bool| -> usize {
        let limit = if full { frame } else { frame.min(MAX_TEXT) };
        limit.saturating_sub(usize::from(GUTTER))
    };
    match block {
        Block::Lines(lines) => {
            let mut lines = lines.clone();
            trim_blank_lines(&mut lines);
            if lines.is_empty() {
                return Vec::new();
            }
            let content = if is_tool_block(block) {
                cap(false)
            } else {
                cap(true)
            };
            plain_block_rows(&lines, content, depth)
        }
        Block::Markdown { src, kind, gutter } => {
            let content = cap(false);
            let mut lines = md_blocks::lines(src, *kind, u16::try_from(content).unwrap_or(u16::MAX));
            trim_blank_lines(&mut lines);
            wrapped_block_rows(&lines, *gutter, content, depth)
        }
        Block::CodeHeader { info, gutter } => {
            let content = cap(true);
            let lines = md_blocks::header_lines(info, u16::try_from(content).unwrap_or(u16::MAX));
            wrapped_block_rows(&lines, *gutter, content, depth)
        }
        Block::Shell { text: shell, hidden } => shell_block_rows(shell, *hidden, width, depth),
        Block::Section { title } => {
            let content = cap(true);
            let lines = shell_blocks::section_rows(title, u16::try_from(content).unwrap_or(u16::MAX));
            wrapped_block_rows(&lines, Gutter::None, content, depth)
        }
        Block::Diff { input } => {
            let content = cap(true);
            let lines = diff_blocks::lines(input, u16::try_from(content).unwrap_or(u16::MAX));
            wrapped_block_rows(&lines, Gutter::None, content, depth)
        }
        Block::Welcome(_) => Vec::new(),
        Block::Context(report) => {
            let content = cap(true);
            let mut lines =
                intro_blocks::context_lines(report, u16::try_from(content).unwrap_or(u16::MAX));
            trim_blank_lines(&mut lines);
            wrapped_block_rows(&lines, Gutter::None, content, depth)
        }
        Block::Note { .. } => Vec::new(),
        Block::User { text: said, agent, .. } => user_rows_at(said, agent.as_deref(), width, depth),
    }
}

// [SOT:tui:ingest] swaps each marker line for its block and groups the plain lines
pub fn ingest(store: &mut Store, sink: &SinkRef, lines: Vec<Line>) {
    for block in resolve(sink, lines) {
        store.push(block);
    }
}

/// The blocks of `lines`, in order: each marker line is its block, plain lines in a row are one block.
pub fn resolve(sink: &SinkRef, lines: Vec<Line>) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut plain = Vec::new();
    for line in lines {
        let Some(id) = line.slot else {
            plain.push(line);
            continue;
        };
        if !plain.is_empty() {
            blocks.push(Block::Lines(std::mem::take(&mut plain)));
        }
        let Some(mut block) = sink.borrow_mut().take(id) else {
            continue;
        };
        let gutter = marker_gutter(&line);
        match &mut block {
            Block::Markdown { gutter: g, .. } | Block::CodeHeader { gutter: g, .. } => *g = gutter,
            _ => {}
        }
        blocks.push(block);
    }
    if !plain.is_empty() {
        blocks.push(Block::Lines(plain));
    }
    blocks
}

/// The gutter a marker line asks for: an orb when its text starts with a non-blank glyph.
fn marker_gutter(line: &Line) -> Gutter {
    match line.agent {
        None => Gutter::None,
        Some(_) => {
            let first = line.spans.first().map_or("", |s| s.text.as_str());
            if first.chars().all(|c| c == ' ') {
                Gutter::Blank
            } else {
                Gutter::Orb
            }
        }
    }
}
