//! The fixes of review 43-W4: the full screen honours the launch erase, and the default config lists the screen.

use std::process::Command;

use crate::tui::alt;
use crate::tui::full::launch_prelude;
use crate::tui::term::LAUNCH_ERASE;

/// Runs `body` in a child test process: the entered flag is process-wide and other tests use it.
fn alone(name: &str, body: fn()) {
    const CHILD: &str = "F43_19_CHILD";
    if std::env::var_os(CHILD).is_some() {
        body();
        return;
    }
    let module = module_path!().split_once("::").expect("a crate prefix").1;
    let out = Command::new(std::env::current_exe().unwrap())
        .args([&format!("{module}::{name}"), "--exact", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && log.contains("1 passed"), "{log}");
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[test]
fn the_scrollback_is_erased_before_the_alternate_screen() {
    alone("the_scrollback_is_erased_before_the_alternate_screen", || {
        let mut out = Vec::new();
        assert!(launch_prelude(&mut out, true, true, true).unwrap());
        let erase = position(&out, LAUNCH_ERASE).expect("the erase sequence");
        let enter = position(&out, alt::ENTER).expect("the enter sequence");
        assert!(erase < enter, "{out:?}");
    });
}

#[test]
fn a_kept_scrollback_is_not_erased() {
    alone("a_kept_scrollback_is_not_erased", || {
        let mut out = Vec::new();
        assert!(launch_prelude(&mut out, true, false, true).unwrap());
        assert_eq!(out, alt::ENTER);
    });
}

#[test]
fn no_clear_on_start_writes_no_erase() {
    alone("no_clear_on_start_writes_no_erase", || {
        let mut out = Vec::new();
        assert!(launch_prelude(&mut out, false, true, true).unwrap());
        assert_eq!(out, alt::ENTER);
    });
}

#[test]
fn a_terminal_without_escape_sequences_gets_nothing() {
    let mut out = Vec::new();
    assert!(!launch_prelude(&mut out, true, true, false).unwrap());
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn the_default_config_lists_the_screen() {
    let table: toml::Table = teff_core::config::DEFAULT_CONFIG_TOML.parse().unwrap();
    let general = table["general"].as_table().expect("a [general] table");
    assert_eq!(general["screen"].as_str(), Some("full"));
}
