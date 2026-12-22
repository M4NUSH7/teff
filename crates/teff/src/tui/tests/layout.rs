//! Layout rules: the launch clear, the stacked header, the 60x15 floor and the density.

use super::vt::Vt;
use super::*;
use crate::tui::term::{self};
use crate::tui::view::{self, Density, floor};
use crate::tui::welcome::{self, LOGO, Welcome};

fn welcome_info() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("anthropic/sonnet-5-5:thinking".into()),
        effort: Some("high".into()),
        cwd: "~/shop-api".into(),
        git: None,
    }
}

// ---- the launch clear ----

#[test]
fn launch_writes_nothing_unless_both_keys_ask_and_the_terminal_takes_escapes() {
    for (clear_on_start, clear_scrollback, ansi) in [(true, false, true), (false, true, true), (false, false, true), (true, true, false)] {
        let vt = Vt::new(80, 24);
        let wrote = term::erase_for_launch(&mut vt.clone(), clear_on_start, clear_scrollback, ansi).unwrap();
        assert!(!wrote, "{clear_on_start} {clear_scrollback} {ansi}");
        assert!(vt.writes().is_empty(), "{clear_on_start} {clear_scrollback} {ansi}: no bytes");
    }
}

// ---- the header ----

#[test]
fn the_header_keeps_its_stacked_and_plain_forms() {
    let stacked = texts(&welcome::lines(&welcome_info(), 40));
    assert!(stacked[0].starts_with('╭') && stacked[0].chars().count() == 40, "{stacked:?}");
    let logo = stacked.iter().position(|r| r.contains(LOGO[0])).expect("the logo");
    let title = stacked.iter().position(|r| r.contains("Teff")).expect("the title");
    assert!(title > logo + 3, "the text is under the logo: {stacked:?}");
    let plain = texts(&welcome::lines(&welcome_info(), 12));
    assert!(!plain[0].contains('╭') && plain.iter().all(|r| r.chars().count() <= 12), "{plain:?}");
}

// ---- the floor ----

#[test]
fn the_floor_and_the_density_follow_the_stated_sizes() {
    for (w, h) in [(59, 30), (80, 14), (52, 12), (0, 0), (60, 14), (59, 15)] {
        assert_eq!(floor(w, h), Some(format!("Terminal too small: {w}x{h}, needs 60x15")), "{w}x{h}");
    }
    for (w, h) in [(60, 15), (80, 24), (200, 60)] {
        assert_eq!(floor(w, h), None, "{w}x{h}");
    }
    assert_eq!(Density::of(100, 30), Density::Comfortable);
    assert_eq!(Density::of(200, 60), Density::Comfortable);
    for (w, h) in [(99, 30), (100, 29), (60, 15), (99, 29)] {
        assert_eq!(Density::of(w, h), Density::Compact, "{w}x{h}");
    }
    assert_eq!(view::MIN_WIDTH, 60);
    assert_eq!(view::MIN_ROWS, 15);
}
