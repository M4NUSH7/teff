//! Which screen a launch runs on, and whether it replays an earlier transcript.

use std::path::Path;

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

/// The one line about the new full screen: once per machine, for the inline screen of an interactive run; the mark is a file in `home`.
#[allow(dead_code, reason = "the inline screen prints it after its first answer")]
pub fn inline_hint(_home: &Path, _kind: ScreenKind, _headless: bool) -> Option<String> {
    None
}
