//! Copy mode: `ctrl+y` selects rows with the keyboard and copies them to the clipboard (43-05b).

#![allow(dead_code, reason = "the full-frame screen opens copy mode and sends it keys")]

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};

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
        self.cursor = last_row;
        self.anchor = None;
        self.error = None;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.anchor = None;
        self.error = None;
    }

    pub fn is_open(&self) -> bool {
        self.open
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
        if !self.open {
            return Keyed::Pass;
        }
        self.error = None;
        let count = store.count(width);
        let page = usize::from(height).saturating_sub(1);
        match key.code {
            KeyCode::Up => {
                let next = self.cursor.saturating_sub(1);
                self.move_to(next, store, width, count, height, scroll);
            }
            KeyCode::Down => {
                let next = (self.cursor + 1).min(count.saturating_sub(1));
                self.move_to(next, store, width, count, height, scroll);
            }
            KeyCode::PageUp => {
                let next = self.cursor.saturating_sub(page);
                self.move_to(next, store, width, count, height, scroll);
            }
            KeyCode::PageDown => {
                let next = (self.cursor + page).min(count.saturating_sub(1));
                self.move_to(next, store, width, count, height, scroll);
            }
            KeyCode::Char('v') => {
                self.anchor = if self.anchor.is_some() { None } else { Some(self.cursor) };
            }
            KeyCode::Char('y') | KeyCode::Enter => self.copy(store, width, clip),
            KeyCode::Esc => self.close(),
            _ => {}
        }
        Keyed::Taken
    }

    /// The footer row: the keys, or the number of selected rows, or the clipboard error.
    pub fn bar(&self, width: u16) -> RLine<'static> {
        let text = if let Some(why) = &self.error {
            format!("copy: {why}")
        } else if let Some(anchor) = self.anchor {
            format!("copy: {} rows  y copy  esc cancel", anchor.abs_diff(self.cursor) + 1)
        } else {
            "copy: v select  y copy  esc cancel".to_owned()
        };
        RLine::from(RSpan::raw(cut(&text, width)))
    }

    /// Draws the selected rows reversed; `first` is the index of `rows[0]` among all rows.
    pub fn mark(&self, rows: &mut [RLine<'static>], first: usize) {
        let Some(anchor) = self.anchor else {
            return;
        };
        let (a, b) = (anchor.min(self.cursor), anchor.max(self.cursor));
        for (i, row) in rows.iter_mut().enumerate() {
            if (a..=b).contains(&(first + i)) {
                for span in &mut row.spans {
                    span.style = span.style.add_modifier(Modifier::REVERSED);
                }
            }
        }
    }

    /// Moves the cursor and scrolls the window when the cursor leaves it.
    fn move_to(&mut self, cursor: usize, store: &mut Store, width: u16, count: usize, height: u16, scroll: &mut ScrollState) {
        if count > 0 {
            self.cursor = cursor.min(count - 1);
        }
        let h = usize::from(height).max(1);
        let start = match scroll.top {
            Some((block, skip)) => (store.row_of_block(width, block) + skip).min(count.saturating_sub(h)),
            None => count.saturating_sub(h),
        };
        let top = if self.cursor < start {
            Some(self.cursor)
        } else if self.cursor + 1 > start + h {
            Some(self.cursor + 1 - h)
        } else {
            None
        };
        if let Some(top) = top {
            if top >= count.saturating_sub(h) {
                scroll.top = None;
            } else {
                let block = store.block_of_row(width, top).unwrap_or(0);
                scroll.top = Some((block, top - store.row_of_block(width, block)));
            }
        }
    }

    /// Copies the rows from the anchor (or the cursor) to the cursor, then closes on success.
    fn copy(&mut self, store: &mut Store, width: u16, clip: &mut dyn FnMut(&str) -> Result<(), String>) {
        let rows = store.plain(width);
        if rows.is_empty() {
            self.close();
            return;
        }
        let last = rows.len() - 1;
        let anchor = self.anchor.unwrap_or(self.cursor).min(last);
        let cursor = self.cursor.min(last);
        let (a, b) = (anchor.min(cursor), anchor.max(cursor));
        match clip(&rows[a..=b].join("\n")) {
            Ok(()) => self.close(),
            Err(why) => self.error = Some(why),
        }
    }
}

/// Writes `text` to the system clipboard; an error is returned as its message.
pub fn system_clip(text: &str) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard.set_text(text).map_err(|e| e.to_string())
}

fn width_of(text: &str) -> usize {
    RSpan::raw(text).width()
}

/// The leading characters of `text` that fit in `width` columns.
fn cut(text: &str, width: u16) -> String {
    let max = usize::from(width);
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += width_of(&c.to_string());
            used <= max
        })
        .collect()
}