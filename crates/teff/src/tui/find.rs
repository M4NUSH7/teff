//! Search in the transcript: `ctrl+f` finds text in the store's rows and scrolls to it (43-05b).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-05b fills the bodies")]

use crossterm::event::KeyEvent;
use ratatui::text::Line as RLine;

use super::block::Keyed;
use super::blocks::Store;
use super::scroll::ScrollState;

// [SOT:tui:find] the query and the current match; matches are the rows containing the query, recomputed at each call
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Find {
    pub query: String,
    pub at: usize,
    open: bool,
}

impl Find {
    pub fn open(&mut self) {
        unimplemented!()
    }

    pub fn close(&mut self) {
        unimplemented!()
    }

    pub fn is_open(&self) -> bool {
        unimplemented!()
    }

    /// While open every key is taken; none passes.
    pub fn on_key(&mut self, key: KeyEvent, store: &mut Store, width: u16, height: u16, scroll: &mut ScrollState) -> Keyed {
        unimplemented!()
    }

    /// The footer row: `find: {query}`, then `{n}/{count}` and `esc close` at the right.
    pub fn bar(&self, count: usize, width: u16) -> RLine<'static> {
        unimplemented!()
    }
}

/// Adds `REVERSED` to the characters of each row that match `query` (ASCII case-insensitive), keeping the other styles.
pub fn highlight(rows: &mut [RLine<'static>], query: &str) {
    unimplemented!()
}
