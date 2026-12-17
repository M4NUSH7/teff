//! The prompt of the full screen: a raised panel whose bar shows the mode, and the rows under it.

#![allow(dead_code, reason = "the full screen draws the prompt box")]

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;

use super::app::App;
use super::theme::{self, Depth, Token};

/// Rows the box takes at `width` columns on a terminal of `rows` rows.
pub fn height(_app: &App, _width: u16, _rows: u16) -> u16 {
    0
}

/// Draws the box, or the permission question that takes its place, in `area`.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, now: Instant) {
    draw_at(frame, area, app, now, theme::depth());
}

/// [`draw`] for a colour depth.
pub fn draw_at(_frame: &mut Frame, _area: Rect, _app: &App, _now: Instant, _depth: Depth) {}

/// The colour of the bar: shell input, a focused agent, or the permission mode.
pub fn accent(_app: &App) -> Token {
    Token::Text
}

/// The row under the text: mode, model and effort at the left, context and cost at the right.
pub fn meta_row(_app: &App, _width: u16) -> RLine<'static> {
    RLine::default()
}

/// The row under the box: the folder and branch at the left, the running work and the keys at the right.
pub fn foot_row(_app: &App, _width: u16) -> RLine<'static> {
    RLine::default()
}
