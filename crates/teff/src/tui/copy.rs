//! Copy mode: `ctrl+y` selects rows with the keyboard and copies them to the clipboard (43-05b).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-05b fills the bodies")]

use crossterm::event::KeyEvent;
use ratatui::text::Line as RLine;

use super::block::Keyed;
use super::blocks::Store;
use super::scroll::ScrollState;

// [SOT:tui:copy] a row cursor and an optional anchor; the rows between them go to the clipboard as plain text
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Copy {
    pub cursor: usize,
    pub anchor: Option<usize>,
    open: bool,
    error: Option<String>,
}

impl Copy {
    /// Opens copy mode with the cursor on `last_row`, the last visible row.
    pub fn open(&mut self, last_row: usize) {
        unimplemented!()
    }

    pub fn close(&mut self) {
        unimplemented!()
    }

    pub fn is_open(&self) -> bool {
        unimplemented!()
    }

    /// While open every key is taken; `clip` receives the copied text.
    pub fn on_key(
        &mut self,
        key: KeyEvent,
        store: &mut Store,
        width: u16,
        height: u16,
        scroll: &mut ScrollState,
        clip: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Keyed {
        unimplemented!()
    }

    /// The footer row: the keys, or the number of selected rows, or the clipboard error.
    pub fn bar(&self, width: u16) -> RLine<'static> {
        unimplemented!()
    }

    /// Draws the selected rows reversed; `first` is the index of `rows[0]` among all rows.
    pub fn mark(&self, rows: &mut [RLine<'static>], first: usize) {
        unimplemented!()
    }
}

/// Writes `text` to the system clipboard; an error is returned as its message.
pub fn system_clip(text: &str) -> Result<(), String> {
    unimplemented!()
}
