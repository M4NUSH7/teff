//! Which screen a launch runs on, and whether it replays an earlier transcript.

#![allow(dead_code, reason = "the launcher calls these")]

use teff_core::config::ScreenKind;

/// The screen to run: `Full` only when it is requested and the terminal takes escape sequences.
// [SOT:tui:mode] the screen a launch runs on: full only when requested and the terminal takes escape sequences
pub fn effective(requested: ScreenKind, ansi: bool) -> ScreenKind {
    match (requested, ansi) {
        (ScreenKind::Full, true) => ScreenKind::Full,
        _ => ScreenKind::Inline,
    }
}

/// Whether the earlier transcript is loaded: only for the full screen with a resumed session.
pub fn replay_wanted(kind: ScreenKind, resumed: bool) -> bool {
    kind == ScreenKind::Full && resumed
}
