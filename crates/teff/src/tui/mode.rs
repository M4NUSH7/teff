//! Which screen a launch runs on, and whether it replays an earlier transcript.

#![allow(dead_code, reason = "the launcher calls these")]

use teff_core::config::ScreenKind;

/// The screen to run: `Full` only when it is requested and the terminal takes escape sequences.
pub fn effective(requested: ScreenKind, ansi: bool) -> ScreenKind {
    let _ = (requested, ansi);
    unimplemented!()
}

/// Whether the earlier transcript is loaded: only for the full screen with a resumed session.
pub fn replay_wanted(kind: ScreenKind, resumed: bool) -> bool {
    let _ = (kind, resumed);
    unimplemented!()
}
