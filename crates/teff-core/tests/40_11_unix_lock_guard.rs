//! The platform-specific test helpers return a value on every platform.

use std::path::PathBuf;

fn run_audit_git() -> String {
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let path = [tests.join("run_audit_git.rs"), tests.join("suite").join("run_audit_git.rs")]
        .into_iter()
        .find(|p| p.is_file())
        .expect("run_audit_git.rs in tests/ or tests/suite/");
    std::fs::read_to_string(path).expect("read run_audit_git.rs")
}

#[test]
fn unix_lock_helper_returns_a_value() {
    let text = run_audit_git();
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let sig = lines
        .windows(2)
        .find(|w| w[0] == "#[cfg(unix)]" && w[1].starts_with("fn lock("))
        .map(|w| w[1])
        .expect("a #[cfg(unix)] fn lock helper");
    assert!(sig.contains(") ->"), "the unix lock helper must return a value, as the Windows one does: {sig}");
}
