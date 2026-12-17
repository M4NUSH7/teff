//! Scrolling of the transcript: a window over the store's rows that follows the end until a page key moves it.

#![allow(dead_code, reason = "the full-frame screen scrolls the transcript through these")]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line as RLine;

use super::block::Keyed;
use super::blocks::Store;

/// Rows one notch of the mouse wheel moves the conversation, an open list or an open output.
pub const WHEEL_ROWS: usize = 3;

// [SOT:tui:scroll] `None` follows the end; `Some((block, skip))` pins the first visible row to a row of a block
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollState {
    pub top: Option<(usize, usize)>,
}

impl ScrollState {
    /// The index of the first visible row and whether the window follows the end.
    pub fn window(&self, store: &mut Store, width: u16, height: u16) -> (usize, bool) {
        let count = store.count(width);
        let last = count.saturating_sub(usize::from(height));
        let Some((block, skip)) = self.top else {
            return (last, true);
        };
        let first = store.row_of_block(width, block);
        let rows = store
            .row_of_block(width, block + 1)
            .saturating_sub(first);
        let start = if rows == 0 {
            first
        } else {
            first + skip.min(rows - 1)
        };
        let top = start.min(last);
        (top, top >= last)
    }

    /// `PageUp`, `PageDown`, `ctrl+Home` and `ctrl+End` are taken; every other key passes.
    pub fn on_key(&mut self, key: KeyEvent, store: &mut Store, width: u16, height: u16) -> Keyed {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let count = store.count(width);
        let last = count.saturating_sub(usize::from(height));
        let step = usize::from(height).saturating_sub(1).max(1);
        let (top, _) = self.window(store, width, height);
        let target = match key.code {
            KeyCode::PageUp => top.saturating_sub(step),
            KeyCode::PageDown => top.saturating_add(step).min(last),
            KeyCode::Home if ctrl => 0,
            KeyCode::End if ctrl => {
                self.top = None;
                return Keyed::Taken;
            }
            _ => return Keyed::Pass,
        };
        self.pin(store, width, target.min(last), last);
        Keyed::Taken
    }

    /// One wheel notch: the window moves `WHEEL_ROWS` rows up or down and follows the end when it gets there.
    pub fn wheel(&mut self, up: bool, store: &mut Store, width: u16, height: u16) {
        let last = store.count(width).saturating_sub(usize::from(height));
        let (top, _) = self.window(store, width, height);
        let target = if up { top.saturating_sub(WHEEL_ROWS) } else { top.saturating_add(WHEEL_ROWS) };
        self.pin(store, width, target.min(last), last);
    }

    /// Pins the first visible row to `target`, or follows the end when `target` is the last window.
    fn pin(&mut self, store: &mut Store, width: u16, target: usize, last: usize) {
        if target >= last {
            self.top = None;
            return;
        }
        let Some(block) = store.block_of_row(width, target) else {
            self.top = None;
            return;
        };
        let skip = target - store.row_of_block(width, block);
        self.top = Some((block, skip));
    }

    /// The rows of the window, `height` of them or fewer when the store is shorter.
    pub fn visible(&self, store: &mut Store, width: u16, height: u16) -> Vec<RLine<'static>> {
        let (top, _) = self.window(store, width, height);
        let count = store.count(width);
        let end = top.saturating_add(usize::from(height)).min(count);
        store.rows(width)[top.min(count)..end].to_vec()
    }
}