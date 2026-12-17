//! The menu overlay: one surface, a search row, tabs, groups, marks and one set of keys for every menu.

#![allow(dead_code, reason = "the full screen draws the menus through it")]

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use teff_core::protocol::StatsView;

use super::menu::{MenuState, Reaction};

/// What the overlay keeps between keys and frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectState {
    /// The text typed in the search row.
    pub query: String,
    /// A slider moved and not saved: the row key and the stop it stands on.
    pub moved: Option<(String, usize)>,
    /// The key of a removal pressed once, waiting for its second press.
    pub armed: Option<String>,
    /// The first row shown.
    pub top: usize,
    /// The row each tab had selected: the tab's command line and the row key.
    pub cursors: Vec<(String, String)>,
    /// The answer to a save, shown in the overlay for a few seconds.
    pub note: Option<String>,
}

/// The indexes into `menu.rows` of the rows shown for the query, in the order shown.
pub fn shown(_menu: &MenuState, _state: &SelectState) -> Vec<usize> {
    Vec::new()
}

/// What `key` does to the overlay and the menu under it.
pub fn on_key(_state: &mut SelectState, _menu: &mut MenuState, _key: KeyEvent) -> Reaction {
    Reaction::default()
}

/// Draws the menu as an overlay in `area`.
pub fn draw(_frame: &mut Frame, _area: Rect, _menu: &MenuState, _state: &SelectState) {}

/// Draws the stats screen as an overlay in `area`.
pub fn draw_stats(_frame: &mut Frame, _area: Rect, _view: &StatsView) {}
