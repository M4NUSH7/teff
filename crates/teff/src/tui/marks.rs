//! The marks of the full screen: one glyph for each way a row, a note or a job can stand, its
//! colour token, and the plain twin that an old console font can draw. One blank column always
//! follows a mark (the text column is one column after the mark column).

use std::sync::OnceLock;

use super::theme::Token;

// [SOT:tui:marks] the marks table: glyph, colour token and plain twin of every state mark

/// A mark of the table, with the colour it is drawn in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// `●` green: a tool that ended, a good result.
    Done,
    /// `●` red: a tool that ended with an error.
    DoneFailed,
    /// `●` dim: information.
    Info,
    /// `◐` purple: running.
    Running,
    /// `◐` yellow: paused.
    Paused,
    /// `◌` dim: a helper that waits for its turn.
    Waiting,
    /// `✓` green: chosen, done in a list.
    Chosen,
    /// `✗` red: failed.
    Failed,
    /// `■` yellow: refused, empty, stopped.
    Refused,
    /// `■` dim: a stopped job.
    Stopped,
    /// `◆` dim: the recommended stop of a slider.
    Recommended,
    /// `▪` yellow: a setting that was changed.
    Changed,
    /// `▪` in the colour of a part: the square of a legend.
    Legend(Token),
    /// The still frame of the moving mark (`orb.rs` draws the moving frames); two columns.
    Moving,
    /// `?` yellow: a helper that asks something.
    Ask,
    /// `+` cyan: a row that starts something.
    Plus,
}

/// Every mark with a fixed colour (the legend square takes its colour from the part).
pub const ALL: [Mark; 15] = [
    Mark::Done,
    Mark::DoneFailed,
    Mark::Info,
    Mark::Running,
    Mark::Paused,
    Mark::Waiting,
    Mark::Chosen,
    Mark::Failed,
    Mark::Refused,
    Mark::Stopped,
    Mark::Recommended,
    Mark::Changed,
    Mark::Moving,
    Mark::Ask,
    Mark::Plus,
];

/// The glyph of a mark and its colour token; `plain` gives the twin for a console whose font
/// lacks the glyph (the twin is the same glyph where the font has it).
pub fn mark(mark: Mark, plain: bool) -> (&'static str, Token) {
    match mark {
        Mark::Done => ("\u{25cf}", Token::Ok),
        Mark::DoneFailed => ("\u{25cf}", Token::Err),
        Mark::Info => ("\u{25cf}", Token::Dim),
        Mark::Running => (if plain { "\u{25cb}" } else { "\u{25d0}" }, Token::Agent),
        Mark::Paused => (if plain { "\u{25cb}" } else { "\u{25d0}" }, Token::Warn),
        Mark::Waiting => (if plain { "\u{b7}" } else { "\u{25cc}" }, Token::Dim),
        Mark::Chosen => (if plain { "\u{221a}" } else { "\u{2713}" }, Token::Ok),
        Mark::Failed => (if plain { "\u{d7}" } else { "\u{2717}" }, Token::Err),
        Mark::Refused => ("\u{25a0}", Token::Warn),
        Mark::Stopped => ("\u{25a0}", Token::Dim),
        Mark::Recommended => (if plain { "\u{25a0}" } else { "\u{25c6}" }, Token::Dim),
        Mark::Changed => ("\u{25aa}", Token::Warn),
        Mark::Legend(token) => ("\u{25aa}", token),
        Mark::Moving => ("\u{2810}\u{2817}", Token::Agent),
        Mark::Ask => ("?", Token::Warn),
        Mark::Plus => ("+", Token::Path),
    }
}

/// The terminal names that draw every glyph of the table.
const KNOWN: [&str; 6] = [
    "WT_SESSION",
    "WEZTERM_EXECUTABLE",
    "ALACRITTY_LOG",
    "ALACRITTY_SOCKET",
    "KITTY_WINDOW_ID",
    "ConEmuPID",
];

/// True when the console cannot be trusted with `◐ ✓ ✗`: Windows, and neither `WT_SESSION` nor
/// another known terminal (a `TERM_PROGRAM` or a `TERM`) is set.
pub fn plain_terminal(env: impl Fn(&str) -> Option<String>) -> bool {
    plain_terminal_on(cfg!(windows), env)
}

/// [`plain_terminal`] for a named system, so that it can be tested everywhere.
pub fn plain_terminal_on(windows: bool, env: impl Fn(&str) -> Option<String>) -> bool {
    if !windows {
        return false;
    }
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    let named = KNOWN.iter().any(|name| set(name));
    let program = set("TERM_PROGRAM");
    let term = env("TERM").is_some_and(|v| !v.is_empty() && v != "dumb");
    !(named || program || term)
}

static PLAIN: OnceLock<bool> = OnceLock::new();

/// Whether this process draws the plain twins, read once from the environment (tests always draw
/// the full glyphs and pass `plain` themselves).
pub fn plain() -> bool {
    *PLAIN.get_or_init(|| !cfg!(test) && plain_terminal(|k| std::env::var(k).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::orb;
    use crate::tui::view::width_of;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn every_mark_has_its_glyph_and_colour() {
        let want = [
            (Mark::Done, "\u{25cf}", Token::Ok),
            (Mark::DoneFailed, "\u{25cf}", Token::Err),
            (Mark::Info, "\u{25cf}", Token::Dim),
            (Mark::Running, "\u{25d0}", Token::Agent),
            (Mark::Paused, "\u{25d0}", Token::Warn),
            (Mark::Waiting, "\u{25cc}", Token::Dim),
            (Mark::Chosen, "\u{2713}", Token::Ok),
            (Mark::Failed, "\u{2717}", Token::Err),
            (Mark::Refused, "\u{25a0}", Token::Warn),
            (Mark::Stopped, "\u{25a0}", Token::Dim),
            (Mark::Recommended, "\u{25c6}", Token::Dim),
            (Mark::Changed, "\u{25aa}", Token::Warn),
            (Mark::Legend(Token::SynNumber), "\u{25aa}", Token::SynNumber),
            (Mark::Ask, "?", Token::Warn),
            (Mark::Plus, "+", Token::Path),
        ];
        for (m, glyph, token) in want {
            assert_eq!(mark(m, false), (glyph, token), "{m:?}");
        }
    }

    #[test]
    fn every_mark_has_a_plain_twin() {
        let want = [
            (Mark::Done, "\u{25cf}"),
            (Mark::DoneFailed, "\u{25cf}"),
            (Mark::Info, "\u{25cf}"),
            (Mark::Running, "\u{25cb}"),
            (Mark::Paused, "\u{25cb}"),
            (Mark::Waiting, "\u{b7}"),
            (Mark::Chosen, "\u{221a}"),
            (Mark::Failed, "\u{d7}"),
            (Mark::Refused, "\u{25a0}"),
            (Mark::Stopped, "\u{25a0}"),
            (Mark::Recommended, "\u{25a0}"),
            (Mark::Changed, "\u{25aa}"),
            (Mark::Legend(Token::Ok), "\u{25aa}"),
            (Mark::Moving, "\u{2810}\u{2817}"),
            (Mark::Ask, "?"),
            (Mark::Plus, "+"),
        ];
        for (m, glyph) in want {
            assert_eq!(mark(m, true).0, glyph, "{m:?}");
            assert_eq!(mark(m, true).1, mark(m, false).1, "the colour does not change: {m:?}");
        }
    }

    #[test]
    fn no_mark_is_the_old_corner_sign() {
        for m in ALL {
            for plain in [false, true] {
                assert!(!mark(m, plain).0.contains('\u{23bf}'), "{m:?}");
            }
        }
    }

    #[test]
    fn a_mark_is_one_column_and_the_moving_mark_two() {
        for m in ALL {
            for plain in [false, true] {
                let want = if m == Mark::Moving { 2 } else { 1 };
                assert_eq!(width_of(mark(m, plain).0), want, "{m:?} plain={plain}");
            }
        }
        assert_eq!(width_of(mark(Mark::Legend(Token::Path), false).0), 1);
    }

    #[test]
    fn the_moving_mark_is_the_still_orb() {
        let still: String = orb::still().iter().map(|s| s.text.as_str()).collect();
        assert_eq!(mark(Mark::Moving, false).0, still);
        assert_eq!(orb::WIDTH, width_of(&still));
    }

    #[test]
    fn plain_only_on_windows_without_a_known_terminal() {
        assert!(plain_terminal_on(true, env(&[])));
        assert!(plain_terminal_on(true, env(&[("TERM", "")])));
        assert!(plain_terminal_on(true, env(&[("TERM", "dumb")])));
        assert!(plain_terminal_on(true, env(&[("PATH", "x")])));
        assert!(!plain_terminal_on(true, env(&[("WT_SESSION", "1")])));
        assert!(!plain_terminal_on(true, env(&[("TERM_PROGRAM", "vscode")])));
        assert!(!plain_terminal_on(true, env(&[("WEZTERM_EXECUTABLE", "x")])));
        assert!(!plain_terminal_on(true, env(&[("ALACRITTY_LOG", "x")])));
        assert!(!plain_terminal_on(true, env(&[("KITTY_WINDOW_ID", "1")])));
        assert!(!plain_terminal_on(true, env(&[("ConEmuPID", "10")])));
        assert!(!plain_terminal_on(true, env(&[("TERM", "xterm-256color")])));
        assert!(!plain_terminal_on(false, env(&[])));
        assert!(!plain_terminal_on(false, env(&[("TERM", "dumb")])));
    }

    #[test]
    fn plain_terminal_follows_the_system() {
        assert_eq!(plain_terminal(env(&[])), cfg!(windows));
        assert!(!plain_terminal(env(&[("WT_SESSION", "1")])));
    }

    #[test]
    fn tests_draw_the_full_glyphs() {
        assert!(!plain());
    }
}
