//! Commands whose printed output is read, not acted on: the full screen shows it as a menu.

use crate::protocol::{Event, Menu, MenuAct};

// [SOT:cmd:screens] The commands whose output becomes a menu in the full screen.
pub const SCREENS: &[&str] = &[];

/// Whether the command `name` with these arguments prints a screen.
pub fn wants(_name: &str, _args: &str) -> bool {
    false
}

/// The menu a screen command's printed text makes; `None` leaves the text as it is.
pub fn menu(_name: &str, _events: &[Event]) -> Option<Menu> {
    None
}

/// The command line a key on a screen runs; `None` when the key does nothing.
pub fn act(_act: &MenuAct) -> Option<String> {
    None
}
