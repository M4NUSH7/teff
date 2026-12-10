//! The layout of the teff-core integration tests: one `suite` binary, nine stay-behind files.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// Files that set process-wide state, race inside one process or time out under its load: they keep their own binaries.
const STAY_BEHIND: [&str; 9] = ["bench_arms", "bench_live", "bench_repeat", "bench_run", "ci_provider", "commands_primaries", "harness_controls", "message_tool_orch", "policy_credentials"];
const HELPERS: [&str; 6] = ["commands_common", "config_common", "loop_common", "mcp_common", "policy_common", "tools_common"];
/// The `.rs` files that move into the suite: 251 at the base minus the stay-behind nine.
const MOVED_COUNT: usize = 242;
/// This file is a frozen test, not a moved one.
const THIS_FILE: &str = "one_binary_layout.rs";

fn tests_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn rs_files(dir: &std::path::Path) -> BTreeSet<String> {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    entries
        .map(|e| e.unwrap())
        .filter(|e| e.file_type().unwrap().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rs"))
        .collect()
}

fn suite_modules() -> BTreeSet<String> {
    let mut files = rs_files(&tests_dir().join("suite"));
    files.remove("main.rs");
    files
}

/// A top-level file that must be in the suite: not stay-behind, not a frozen `NN_` test, not this file.
fn is_moved(name: &str) -> bool {
    let stem = name.trim_end_matches(".rs");
    !STAY_BEHIND.contains(&stem) && name != THIS_FILE && !name.starts_with(|c: char| c.is_ascii_digit())
}

#[test]
fn suite_main_declares_every_module() {
    let main = tests_dir().join("suite").join("main.rs");
    let text = fs::read_to_string(&main).unwrap_or_else(|e| panic!("{}: {e}", main.display()));
    let declared: BTreeSet<&str> = text.lines().map(str::trim).collect();
    let modules = suite_modules();
    assert!(!modules.is_empty(), "tests/suite/ holds no module file yet");
    let missing: Vec<&String> =
        modules.iter().filter(|name| !declared.contains(format!("mod {};", name.trim_end_matches(".rs")).as_str())).collect();
    assert!(missing.is_empty(), "files with no `mod` line in suite/main.rs: {missing:?}");
}

#[test]
fn moved_files_are_gone_from_the_top_level() {
    let top = rs_files(&tests_dir());
    let twice: Vec<String> = suite_modules().into_iter().filter(|name| top.contains(name)).collect();
    assert!(twice.is_empty(), "in both tests/ and tests/suite/: {twice:?}");
    let left: Vec<&String> = top.iter().filter(|name| is_moved(name)).collect();
    assert!(left.is_empty(), "{} files not moved to tests/suite/, first: {:?}", left.len(), left.iter().take(5).collect::<Vec<_>>());
}

#[test]
fn stay_behind_files_stay_and_are_not_in_the_suite() {
    let top = rs_files(&tests_dir());
    let suite = suite_modules();
    for name in STAY_BEHIND {
        let file = format!("{name}.rs");
        assert!(top.contains(&file), "{file} is not at the top level of tests/");
        assert!(!suite.contains(&file), "{file} moved into tests/suite/");
    }
    assert_eq!(suite.len(), MOVED_COUNT, "tests/suite/ holds {} files besides main.rs", suite.len());
}

#[test]
fn helper_folders_live_in_the_suite() {
    let tests = tests_dir();
    for helper in HELPERS {
        assert!(tests.join("suite").join(helper).join("mod.rs").is_file(), "tests/suite/{helper}/mod.rs is missing");
        assert!(!tests.join(helper).exists(), "tests/{helper} is still at the top level");
    }
    assert!(tests.join("fixtures").is_dir(), "tests/fixtures/ must stay at the top level");
}
