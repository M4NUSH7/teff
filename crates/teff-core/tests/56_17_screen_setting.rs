//! The screen settings are removed: a config that still holds them loads, and `inline` is warned once.

use std::fs;

use teff_core::config::schema::Registry;
use teff_core::config::{self, Library, TeffHome, rules};

/// The load warnings of a global `config.toml` holding `text`.
fn warnings(text: &str) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    fs::create_dir_all(tmp.path().join("home")).unwrap();
    fs::create_dir_all(&root).unwrap();
    let home = TeffHome::at(tmp.path().join("home"));
    fs::write(home.root().join("config.toml"), text).unwrap();
    let project = teff_store::project::discover(&root).unwrap();
    let library = Library::open(&home).unwrap();
    let (settings, _) = config::load_with_sources(&home, &project, &library, &root).unwrap();
    settings.warnings
}

#[test]
fn a_config_with_the_inline_screen_loads_with_one_warning_that_says_it_was_removed() {
    let found = warnings("[general]\nscreen = \"inline\"\nresize_settle_ms = 400\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("general.screen"), "{found:?}");
    assert!(found[0].contains("removed"), "{found:?}");
}

#[test]
fn the_old_default_lines_load_without_a_warning() {
    let found = warnings("[general]\nscreen = \"full\"\nresize_settle_ms = 400\n");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_screen_settings_are_not_in_the_settings_registry() {
    for key in ["general.screen", "general.resize_settle_ms"] {
        assert!(Registry::shared().get(key).is_none(), "{key} is in the schema");
        assert!(rules::rule(key).is_none(), "{key} has a rule");
    }
}
