//! The full frame: header row, transcript, optional sidebar column, the prompt chrome and the footer row (43-02).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-02 fills the bodies")]

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;

use super::app::App;
use super::block::{FooterState, SidebarMode};

/// The rectangles of the full frame for one terminal size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub header: Rect,
    pub body: Rect,
    pub transcript: Rect,
    pub sidebar: Option<Rect>,
    pub footer: Rect,
}

/// What one draw of the frame shows, besides the app.
#[derive(Clone, Debug)]
pub struct FrameParts {
    /// The visible window of the store's rows.
    pub tail: Vec<RLine<'static>>,
    /// False while the window is scrolled away from the end: the live rows are not drawn.
    pub following: bool,
    pub sidebar: Option<(SidebarMode, Vec<RLine<'static>>)>,
    pub footer: FooterState,
}

// [SOT:tui:geometry] where the header, transcript, sidebar and footer sit; `None` below the floor
pub fn geometry(area: Rect, sidebar: SidebarMode) -> Option<Geometry> {
    unimplemented!()
}

/// `{project} \u{b7} {branch}` at the left, the context share and cost (and turns from 120 columns) at the right.
pub fn header_row(app: &App, width: u16) -> RLine<'static> {
    unimplemented!()
}

/// The key hints, the scrolled notice or the custom row, cut to `width`.
pub fn footer_row(width: u16, state: &FooterState) -> RLine<'static> {
    unimplemented!()
}

/// `{mode} \u{b7} {model}`, the title of the prompt frame.
pub fn prompt_title(app: &App) -> String {
    unimplemented!()
}

// [SOT:tui:frame] one draw of the whole screen over one buffer; keeps no state and reads no terminal
pub fn draw(frame: &mut Frame, app: &App, parts: &FrameParts, now: Instant) {
    unimplemented!()
}
