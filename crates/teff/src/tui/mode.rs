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

/// The mark that says the hint was shown: a file in the teff home.
const HINT_MARK: &str = "full-screen-hint";

/// The one line about the new full screen: once per machine, for the inline screen of an interactive run; the mark is a file in `home`.
pub fn inline_hint(home: &Path, kind: ScreenKind, headless: bool) -> Option<String> {
    if kind != ScreenKind::Inline || headless {
        return None;
    }
    let mark = home.join(HINT_MARK);
    if mark.exists() {
        return None;
    }
    // a mark that cannot be written would say the line at every start
    std::fs::write(&mark, b"shown\n").ok()?;
    Some(teff_core::trouble::build("There is a new full screen", "You use the older inline screen, set in config.toml.", "/settings screen switches"))
}
