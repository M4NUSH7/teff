//! Tests start the binary with every key-like variable removed from its environment.

mod common;

use std::ffi::OsStr;
use std::process::Command;

const COMMON: &str = include_str!("common/mod.rs");

fn env_of<'a>(cmd: &'a Command, name: &str) -> Option<Option<&'a OsStr>> {
    cmd.get_envs().find(|(k, _)| *k == OsStr::new(name)).map(|(_, v)| v)
}

#[test]
fn key_name_rule_matches_the_table() {
    let keys = [
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "GOOGLE_GENERATIVE_AI_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "GITHUB_TOKEN",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "openrouter_api_key",
    ];
    for name in keys {
        assert!(common::is_key_name(name), "{name} must be a key name");
    }
    let plain = ["PATH", "HOME", "TEFF_HOME", "TEFF_RTK_PINS", "TEFF_RELEASE_BASE", "KEYBOARD_LAYOUT", "NO_COLOR"];
    for name in plain {
        assert!(!common::is_key_name(name), "{name} must not be a key name");
    }
}

#[test]
fn scrub_removes_key_named_variables_from_a_command() {
    let mut cmd = Command::new("teff");
    cmd.env("FAKE_PROVIDER_API_KEY", "v").env("PLAIN_SETTING", "v");
    common::scrub_keys(&mut cmd);
    assert_eq!(env_of(&cmd, "FAKE_PROVIDER_API_KEY"), Some(None));
    assert_eq!(env_of(&cmd, "PLAIN_SETTING"), Some(Some(OsStr::new("v"))));
}

#[test]
fn scrub_marks_every_inherited_key_variable_for_removal() {
    let mut cmd = Command::new("teff");
    common::scrub_keys(&mut cmd);
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if common::is_key_name(name) {
            assert_eq!(env_of(&cmd, name), Some(None), "{name} must be marked for removal");
        }
    }
}

#[test]
fn run_teff_scrubs_before_it_applies_extra_env() {
    let spawn = COMMON.find("Command::new(env!(\"CARGO_BIN_EXE_teff\"))").expect("run_teff builds its command");
    let after = &COMMON[spawn..];
    let scrub = after.find("scrub_keys(&mut cmd)").expect("run_teff calls scrub_keys(&mut cmd)");
    let extra = after.find("for (k, v) in extra_env").expect("run_teff applies extra_env");
    assert!(scrub < extra, "scrub_keys(&mut cmd) must come before the extra_env loop");
}

#[test]
fn every_test_that_builds_its_own_command_scrubs() {
    let spawn = "Command::new(env!(\"CARGO_BIN_EXE_teff\"))";
    let scrub = "scrub_keys(&mut cmd)";
    let files = [
        ("headless.rs", include_str!("headless.rs")),
        ("run_image.rs", include_str!("run_image.rs")),
        ("init_teff_test.rs", include_str!("init_teff_test.rs")),
        ("upgrade_010.rs", include_str!("upgrade_010.rs")),
    ];
    for (name, text) in files {
        let spawns = text.matches(spawn).count();
        let scrubs = text.matches(scrub).count();
        assert!(spawns > 0, "{name} no longer spawns the binary itself");
        assert!(scrubs >= spawns, "{name} spawns teff {spawns} time(s) but scrubs {scrubs} time(s)");
    }
}
