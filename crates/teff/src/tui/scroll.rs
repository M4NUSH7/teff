//! Scrolling of the transcript: a window over the store's rows that follows the end until a page key moves it (43-05a).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-05a fills the bodies")]

use crossterm::event::KeyEvent;
use ratatui::text::Line as RLine;

use super::block::Keyed;
use super::blocks::Store;

// [SOT:tui:scroll] `None` follows the end; `Some((block, skip))` pins the first visible row to a row of a block
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollState {
    pub top: Option<(usize, usize)>,
}

impl ScrollState {
    /// The index of the first visible row and whether the window follows the end.
    pub fn window(&self, store: &mut Store, width: u16, height: u16) -> (usize, bool) {
        unimplemented!()
    }

    /// `PageUp`, `PageDown`, `ctrl+Home` and `ctrl+End` are taken; every other key passes.
    pub fn on_key(&mut self, key: KeyEvent, store: &mut Store, width: u16, height: u16) -> Keyed {
        unimplemented!()
    }

    /// The rows of the window, `height` of them or fewer when the store is shorter.
    pub fn visible(&self, store: &mut Store, width: u16, height: u16) -> Vec<RLine<'static>> {
        unimplemented!()
    }
}
