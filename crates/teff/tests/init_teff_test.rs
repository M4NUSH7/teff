//! `teff init-teff` against a temporary home and a git-less project folder.

mod common;

use std::path::Path;
use std::process::Output;

use common::{Sandbox, stderr, stdout};

fn init_teff(sb: &Sandbox, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.arg("init-teff")
        .args(args)
        .env("TEFF_HOME", sb.home.path())
        .env("HOME", sb.home.path().join("user"))
        .env("USERPROFILE", sb.home.path().join("user"))
        .current_dir(dir)
        .output()
        .expect("execute teff")
}

fn doctor(sb: &Sandbox, dir: &Path) -> String {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let out = cmd
        .arg("doctor")
        .env("TEFF_HOME", sb.home.path())
        .env("HOME", sb.home.path().join("user"))
        .env("USERPROFILE", sb.home.path().join("user"))
        .current_dir(dir)
        .output()
        .expect("execute teff");
    stdout(&out)
}

fn trust_line(report: &str) -> String {
    report
        .lines()
        .find(|l| l.split_whitespace().nth(1) == Some("trust"))
        .unwrap_or_else(|| panic!("no trust line in:\n{report}"))
        .to_string()
}

#[test]
fn fresh_folder_gets_four_files_then_keeps_them() {
    let sb = Sandbox::new(&[]);
    let proj = tempfile::tempdir().unwrap();

    let first = init_teff(&sb, proj.path(), &[]);
    assert!(first.status.success(), "{}", stderr(&first));
    let text = stdout(&first);
    assert_eq!(text.lines().filter(|l| l.starts_with("wrote ")).count(), 12, "{text}");
    assert!(text.contains("wrote .bld/README.md") && text.contains("wrote .teff/templates/bld/spec.md"), "{text}");
    assert!(text.contains("pinned the project's .teff/ as approved"), "{text}");

    let second = init_teff(&sb, proj.path(), &[]);
    assert!(second.status.success(), "{}", stderr(&second));
    let text = stdout(&second);
    assert_eq!(text.lines().filter(|l| l.starts_with("kept ")).count(), 12, "{text}");
    assert_eq!(text.lines().filter(|l| l.starts_with("wrote ")).count(), 0, "{text}");
}

#[test]
fn untrusted_config_is_pinned_only_with_yes() {
    let sb = Sandbox::new(&[]);
    let proj = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(proj.path().join(".teff")).unwrap();
    std::fs::write(
        proj.path().join(".teff").join("config.toml"),
        "[permissions]\nallow = [\"shell(ls)\"]\n",
    )
    .unwrap();

    let without = init_teff(&sb, proj.path(), &[]);
    assert!(without.status.success(), "{}", stderr(&without));
    let text = stdout(&without);
    assert!(text.contains("still needs your approval"), "{text}");
    assert!(!text.contains("pinned"), "{text}");
    assert!(trust_line(&doctor(&sb, proj.path())).starts_with("warn"), "doctor trust should not be ok");

    let with = init_teff(&sb, proj.path(), &["--yes"]);
    assert!(with.status.success(), "{}", stderr(&with));
    assert!(stdout(&with).contains("pinned the project's .teff/ as approved"));
    assert!(trust_line(&doctor(&sb, proj.path())).starts_with("ok"));
}
