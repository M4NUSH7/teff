//! `teff bench --harness FILE` needs `--live` and reads its file before any run starts.

use std::path::Path;
use std::process::{Command, Output, Stdio};

// Spawns teff with a cleared environment so no provider key reaches it.
fn bench(args: &[&str], home: &Path, project: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    cmd.env_clear();
    for keep in ["PATH", "SystemRoot", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    cmd.arg("bench")
        .args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .expect("run teff")
}

#[test]
fn harness_flag_needs_live() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let out = bench(&["--harness", "x.toml"], home.path(), project.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("required") && stderr.contains("--live"), "the flag must require --live: {stderr}");
}

#[test]
fn a_missing_harness_file_stops_before_any_run() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let out = bench(&["--live", "--yes", "--harness", "nope.toml"], home.path(), project.path());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr: {stderr}");
    assert!(stderr.contains("nope.toml"), "stderr names the file: {stderr}");
    assert!(!project.path().join(".teff").exists(), "nothing ran in the project");
}
