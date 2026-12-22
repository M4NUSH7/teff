//! The layout of the teff-core integration tests: one `suite` binary, nine stay-behind files.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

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
