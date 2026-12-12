//! The first `/settings` view: twelve controls, two of them model pickers, and one key to the advanced view.

use std::path::Path;

use crate::config::{Target, TeffHome};
use crate::engine::CommandCx;
use crate::protocol::MenuAct;

/// The menu id of the first view; the advanced view keeps `config`.
pub const FIRST_MENU: &str = "settings";

/// One row of the first view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    /// The row key and the id the controls are listed by.
    pub id: &'static str,
    pub title: &'static str,
    /// The registry keys the control reads and writes; five for effort, one for the rest.
    pub keys: &'static [&'static str],
}

/// What the first view asks of the screen after a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Advanced,
}

// [SOT:settings:first-view] `controls` lists the twelve rows of the first view, in order.
pub fn controls() -> [Control; 12] {
    unimplemented!("46-02: settings_first::controls")
}

/// Draws the first view with `selected` under the cursor.
pub fn open(_cx: &CommandCx<'_>, _home: &TeffHome, _launch: &Path, _selected: Option<&str>) {
    unimplemented!("46-02: settings_first::open")
}

/// Handles a key of the first view: a pick, a typed value, Enter on a model row, or `a` for the advanced view.
pub fn act(_act: &MenuAct, _cx: &mut CommandCx<'_>, _home: &TeffHome, _launch: &Path, _target: Option<Target>) -> Next {
    unimplemented!("46-02: settings_first::act")
}
