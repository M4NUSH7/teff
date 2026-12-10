//! The `teff` binary's front-end arms: `run`, bare `teff`, `projects open`, `--yolo`.

mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn teff(args: &[&str], home: &Path, project: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .env_remove("NO_COLOR")
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .expect("run teff")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_lists_run_and_the_yolo_flag() {
    let dir = tempfile::tempdir().unwrap();
    let out = teff(&["--help"], &dir.path().join("home"), dir.path());
    let help = text(&out.stdout);
    assert!(out.status.success());
    assert!(help.contains("run"), "{help}");
    assert!(help.contains("--yolo"), "{help}");
    assert!(help.contains("[PROMPT]"), "{help}");
}

#[test]
fn subcommands_still_parse_next_to_the_positional_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let out = teff(&["--yolo", "projects", "list"], &home, dir.path());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = teff(&["projects", "list", "--yolo"], &home, dir.path());
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = teff(&["run"], &home, dir.path());
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("<PROMPT>"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn projects_open_reports_an_unknown_project() {
    let dir = tempfile::tempdir().unwrap();
    let out = teff(
        &["projects", "open", "nope"],
        &dir.path().join("home"),
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr).trim(), "error  no project named nope");
}

#[test]
fn run_with_no_model_prints_an_error_and_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let out = teff(
        &["run", "list the files"],
        &dir.path().join("home"),
        &project,
    );
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    let last = stdout.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("tokens in 0 out 0"),
        "usage line missing:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("error  ") || stderr.contains("error  "),
        "no error line:\n{stdout}\n{stderr}"
    );
    assert!(!stdout.contains('\x1b'), "plain output when piped");
}
