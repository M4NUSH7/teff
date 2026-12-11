//! The sidebar: context meter, cache share, cost, elapsed time, the plan and the changed files (43-06).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-06 fills the bodies")]

use std::time::Instant;

use ratatui::text::Line as RLine;

use super::app::App;
use super::block::SidebarMode;

/// Columns of a sidebar column.
pub const SIDEBAR_COLS: u16 = 32;

/// Whether the user pinned the sidebar open or shut; `None` follows the width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidebarState {
    pub pinned: Option<bool>,
}

impl SidebarState {
    /// `Column` from 120 columns, `Overlay` when pinned open below that, `Hidden` otherwise.
    pub fn mode(&self, width: u16) -> SidebarMode {
        unimplemented!()
    }

    /// Flips the effective mode at `width`.
    pub fn toggle(&mut self, width: u16) {
        unimplemented!()
    }
}

// [SOT:tui:sidebar] exactly `height` rows, each at most `width` columns, a pure function of the app and the clock
pub fn rows(app: &App, width: u16, height: u16, now: Instant) -> Vec<RLine<'static>> {
    unimplemented!()
}
