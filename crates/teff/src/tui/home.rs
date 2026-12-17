//! The first screen: the wordmark centred above the prompt, until the first turn.

#![allow(dead_code, reason = "the full screen draws the first screen")]

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;

use super::app::App;
use super::blocks::Store;
use super::theme::{self, Depth, Token};

/// The wordmark, 19 columns by 6 rows; `#` is a lit module.
pub const GLYPHS: [&str; 6] = [
    ".#.........###..###",
    "####.####..#....#..",
    ".#...#..#.####.####",
    ".#...####..#....#..",
    ".#...#.....#....#..",
    ".###.####..#....#..",
];

/// Where the parts of the first screen stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HomeLayout {
    pub logo: Rect,
    pub note: Rect,
    pub prompt: Rect,
    pub foot: Rect,
}

/// The colour of one module of the wordmark grid (7 rows by 20 columns).
pub fn cell(_row: usize, _col: usize) -> Option<Token> {
    None
}

/// The wordmark that fits `width` by `height`: large, small, or no rows.
pub fn logo(width: u16, height: u16) -> Vec<RLine<'static>> {
    logo_at(width, height, theme::depth())
}

/// [`logo`] for a colour depth.
pub fn logo_at(_width: u16, _height: u16, _depth: Depth) -> Vec<RLine<'static>> {
    Vec::new()
}

/// Whether the first screen shows: no turn yet and nothing in the store but the welcome.
pub fn shows(_app: &App, _store: &Store) -> bool {
    false
}

/// The rects of the first screen in `area` for a prompt of `prompt_h` rows; `None` when they do not fit.
pub fn layout(_area: Rect, _prompt_h: u16) -> Option<HomeLayout> {
    None
}

/// Draws the wordmark and the note; the caller draws the prompt and the foot.
pub fn draw(_frame: &mut Frame, _app: &App, _layout: &HomeLayout) {}
