//! The command palette: a filtered list of the primary commands and the screen's own actions (43-07b fills it).

#![allow(dead_code, unused_variables, reason = "shell: unit 43-07b fills the bodies")]

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::text::Line as RLine;
use teff_core::protocol::CommandInfo;

use super::block::Action;
use super::dialog::Dialog;

/// One row of the palette: what it is called, a hint at the right and what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub hint: String,
    pub action: Action,
}

/// What a key did to the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteKey {
    Stay,
    Close,
    Run(Action),
}

// [SOT:tui:cmdpalette] the query, every item, the indexes of the items that match and the selected one
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteState {
    pub query: String,
    pub rows: Vec<Item>,
    pub shown: Vec<usize>,
    pub selected: usize,
}

/// The palette as a dialog over the commands the engine listed.
pub fn open(commands: &[CommandInfo]) -> Dialog {
    Dialog::Palette(PaletteState::new(commands))
}

impl PaletteState {
    pub fn new(commands: &[CommandInfo]) -> PaletteState {
        // neutral until the command palette is built: no items
        let _ = commands;
        PaletteState::default()
    }

    /// Enter runs the selected item and Esc closes; 43-07b adds the typing and the movement.
    pub fn on_key(&mut self, key: KeyEvent) -> PaletteKey {
        match key.code {
            KeyCode::Enter => self
                .shown
                .get(self.selected)
                .and_then(|i| self.rows.get(*i))
                .map_or(PaletteKey::Close, |item| PaletteKey::Run(item.action.clone())),
            KeyCode::Esc => PaletteKey::Close,
            _ => PaletteKey::Stay,
        }
    }

    pub fn rows(&self, width: u16, height: u16) -> Vec<RLine<'static>> {
        // neutral until the command palette is built: draws nothing
        let _ = (width, height);
        Vec::new()
    }
}
