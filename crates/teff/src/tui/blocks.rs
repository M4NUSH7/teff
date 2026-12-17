//! The transcript of the full-frame screen as a store of blocks, laid out per width (43-01).

#![allow(dead_code, reason = "the cache counters are read by the frozen test only")]

use ratatui::text::Line as RLine;

use super::app::{agent_line, echo, AGENT_GUTTER};
use super::block::{Block, Gutter, SinkRef};
use super::theme::{self, Depth};
use super::view;
use crate::transcript::{diff_blocks, intro_blocks, md_blocks, shell_blocks, Line};

/// The widths whose rows the store keeps before dropping the least recently used one.
const MAX_WIDTHS: usize = 4;

/// Columns before every text of the conversation; the markers stand in them.
pub const GUTTER: u16 = 3;

/// The rows of a message the user sent, at `width` columns; `agent` names the agent it went to.
pub fn user_rows(text: &str, agent: Option<&str>, width: u16) -> Vec<RLine<'static>> {
    user_rows_at(text, agent, width, theme::depth())
}

/// [`user_rows`] for a colour depth.
pub fn user_rows_at(_text: &str, _agent: Option<&str>, _width: u16, _depth: Depth) -> Vec<RLine<'static>> {
    Vec::new()
}

/// The rows of every block at one width.
struct Cached {
    width: u16,
    used: u64,
    blocks: Vec<Vec<RLine<'static>>>,
    rows: Vec<RLine<'static>>,
}

impl Cached {
    fn new(width: u16, used: u64) -> Cached {
        Cached {
            width,
            used,
            blocks: Vec::new(),
            rows: Vec::new(),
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

    /// Every row of every block at `width`, in order.
    pub fn rows(&mut self, width: u16) -> &[RLine<'static>] {
        &self.ensure(width).rows
    }

    /// The text of each row, trailing spaces trimmed.
    pub fn plain(&mut self, width: u16) -> Vec<String> {
        self.rows(width)
            .iter()
            .map(|row| {
                let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
                text.trim_end().to_owned()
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
        let rows = layout(block, cached.width);
        cached.rows.extend(rows.iter().cloned());
        cached.blocks.push(rows);
        *laid += 1;
    }
}

// [SOT:tui:layout] a pure function of the block and the width of the frame being drawn
pub fn layout(block: &Block, width: u16) -> Vec<RLine<'static>> {
    let frame = usize::from(width);
    let text = |gutter: Gutter| match gutter {
        Gutter::None => width,
        Gutter::Orb | Gutter::Blank => width.saturating_sub(AGENT_GUTTER as u16),
    };
    match block {
        Block::Lines(lines) => view::rows_of(lines, frame),
        Block::Markdown { src, kind, gutter } => {
            let lines = md_blocks::lines(src, *kind, text(*gutter));
            view::rows_of(&with_gutter(lines, *gutter), frame)
        }
        Block::CodeHeader { info, gutter } => {
            let lines = md_blocks::header_lines(info, text(*gutter));
            view::rows_of(&with_gutter(lines, *gutter), frame)
        }
        Block::Shell { text: shell, hidden } => {
            let lines = shell_blocks::shell_rows(shell, *hidden, width);
            view::rows_of(&lines, frame)
        }
        Block::Section { title } => {
            let lines = shell_blocks::section_rows(title, width);
            view::rows_of(&lines, frame)
        }
        Block::Diff { input } => view::rows_of(&diff_blocks::lines(input, width), frame),
        Block::Welcome(info) => view::rows_of(&intro_blocks::welcome_lines(info, width), frame),
        Block::Context(report) => view::rows_of(&intro_blocks::context_lines(report, width), frame),
        Block::User { text: said, agent: _ } => {
            let mut lines = echo(said, false);
            lines.pop();
            view::rows_of(&lines, frame)
        }
    }
}

/// Puts the orb gutter on `lines` as `gutter` asks.
fn with_gutter(lines: Vec<Line>, gutter: Gutter) -> Vec<Line> {
    match gutter {
        Gutter::None => lines,
        Gutter::Blank => lines.into_iter().map(|l| agent_line(l, false)).collect(),
        Gutter::Orb => lines
            .into_iter()
            .enumerate()
            .map(|(i, l)| agent_line(l, i == 0))
            .collect(),
    }
}

// [SOT:tui:ingest] swaps each marker line for its block and groups the plain lines
pub fn ingest(store: &mut Store, sink: &SinkRef, lines: Vec<Line>) {
    let mut plain = Vec::new();
    for line in lines {
        let Some(id) = line.slot else {
            plain.push(line);
            continue;
        };
        if !plain.is_empty() {
            store.push(Block::Lines(std::mem::take(&mut plain)));
        }
        let Some(mut block) = sink.borrow_mut().take(id) else {
            continue;
        };
        let gutter = marker_gutter(&line);
        match &mut block {
            Block::Markdown { gutter: g, .. } | Block::CodeHeader { gutter: g, .. } => *g = gutter,
            _ => {}
        }
        store.push(block);
    }
    if !plain.is_empty() {
        store.push(Block::Lines(plain));
    }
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
