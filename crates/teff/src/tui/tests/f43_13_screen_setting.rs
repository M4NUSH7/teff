//! Tests of the screen setting: which screen runs, when a transcript is replayed, the default and the launcher's use of both.

use teff_core::config::schema::Registry;
use teff_core::config::{General, ScreenKind};

use crate::tui::mode::{effective, replay_wanted};

const LAUNCH: &str = include_str!("../../launch.rs");

#[test]
fn full_when_requested_and_ansi() {
    assert_eq!(effective(ScreenKind::Full, true), ScreenKind::Full);
}

#[test]
fn inline_without_escape_sequences() {
    assert_eq!(effective(ScreenKind::Full, false), ScreenKind::Inline);
}

#[test]
fn inline_stays_inline() {
    assert_eq!(effective(ScreenKind::Inline, true), ScreenKind::Inline);
    assert_eq!(effective(ScreenKind::Inline, false), ScreenKind::Inline);
}

#[test]
fn replay_only_for_full_and_resumed() {
    assert!(replay_wanted(ScreenKind::Full, true));
    assert!(!replay_wanted(ScreenKind::Full, false));
    assert!(!replay_wanted(ScreenKind::Inline, true));
    assert!(!replay_wanted(ScreenKind::Inline, false));
}

#[test]
fn the_default_is_full() {
    assert_eq!(General::default().screen, ScreenKind::Full);
    let row = Registry::shared().get("general.screen").expect("the registry row general.screen");
    assert_eq!(row.default.as_ref().and_then(toml::Value::as_str), Some("full"));
}

#[test]
fn launch_reads_the_setting_and_uses_run_with() {
    for needle in ["general.screen", "mode::effective", "tui::run_with("] {
        assert!(LAUNCH.contains(needle), "launch.rs lacks {needle}");
    }
    assert!(!LAUNCH.contains("tui::run("), "launch.rs still calls tui::run(");
}

#[test]
fn launch_warns_and_continues_on_a_replay_error() {
    assert!(LAUNCH.contains("could not read the earlier transcript"));
}
