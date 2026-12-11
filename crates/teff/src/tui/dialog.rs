//! The dialog stack: overlays drawn over the transcript; the top one takes the keys (43-07a).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-07a fills the bodies")]

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;

use super::block::Keyed;
use super::cmdpalette::PaletteState;

/// The deepest the stack goes; a push beyond it is ignored.
pub const MAX_DEPTH: usize = 4;

#[derive(Clone, Debug)]
pub enum Dialog {
    Notice { title: String, rows: Vec<String> },
    Palette(PaletteState),
}

// [SOT:tui:dialog] the open dialogs, the last pushed on top
#[derive(Clone, Debug, Default)]
pub struct DialogStack {
    stack: Vec<Dialog>,
}

impl DialogStack {
    pub fn push(&mut self, dialog: Dialog) {
        unimplemented!()
    }

    pub fn pop(&mut self) -> Option<Dialog> {
        unimplemented!()
    }

    pub fn top(&self) -> Option<&Dialog> {
        unimplemented!()
    }

    pub fn top_mut(&mut self) -> Option<&mut Dialog> {
        unimplemented!()
    }

    pub fn len(&self) -> usize {
        unimplemented!()
    }

    pub fn is_empty(&self) -> bool {
        unimplemented!()
    }

    pub fn clear(&mut self) {
        unimplemented!()
    }

    /// `Pass` on an empty stack; otherwise the top dialog takes the key and `Esc` pops it.
    pub fn on_key(&mut self, key: KeyEvent) -> Keyed {
        unimplemented!()
    }
}

/// Draws the top dialog centred in `area`, over a cleared rectangle; nothing when `area` is under 20 x 5.
pub fn draw(frame: &mut Frame, area: Rect, stack: &DialogStack) {
    unimplemented!()
}
