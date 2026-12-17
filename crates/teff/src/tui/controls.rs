//! Toggles and sliders of a menu row: how a control is drawn and what a key does to it.

#![allow(dead_code, reason = "the select overlay draws and keys the controls")]

use crossterm::event::KeyEvent;
use ratatui::text::Span as RSpan;
use teff_core::protocol::Control;

/// What a key did to a control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlKey {
    /// The control does not take the key.
    Pass,
    /// The slider moved to this stop; nothing is saved.
    Move(usize),
    /// Save this value.
    Save(String),
    /// Open the editor for a typed value.
    Type,
    /// Put an unsaved move back.
    Back,
}

/// The control drawn in `width` columns; `at` is the stop shown, `focused` marks the selected row.
pub fn spans(_control: &Control, _at: Option<usize>, _focused: bool, _width: u16) -> Vec<RSpan<'static>> {
    Vec::new()
}

/// The note under a slider: the recommended stop when `at` is not on it, else empty.
pub fn note(_control: &Control, _at: Option<usize>) -> String {
    String::new()
}

/// What `key` does to `control` standing at `at`.
pub fn on_key(_control: &Control, _at: Option<usize>, _key: KeyEvent) -> ControlKey {
    ControlKey::Pass
}
