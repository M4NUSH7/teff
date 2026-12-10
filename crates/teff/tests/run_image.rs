//! `teff run --image`: a bad image stops the run before any model call.

mod common;

use std::path::{Path, PathBuf};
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

fn fixture(name: &str) -> String {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/images")
        .join(name);
    path.display().to_string()
}

fn scratch() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    (dir, home, project)
}

#[test]
fn help_lists_the_image_flag() {
    let (_dir, home, project) = scratch();
    let out = teff(&["run", "--help"], &home, &project);
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("--image"), "{}", text(&out.stdout));
}

#[test]
fn a_missing_image_exits_two_before_any_call() {
    let (_dir, home, project) = scratch();
    let out = teff(
        &["run", "--image", &fixture("alpha.png"), "--image", "nope.png", "describe"],
        &home,
        &project,
    );
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(2), "{stdout}\n{stderr}");
    assert!(stderr.contains("error  "), "{stderr}");
    assert!(stderr.contains("nope.png"), "{stderr}");
    assert!(!stdout.contains("tokens in"), "no session ran:\n{stdout}");
}

#[test]
fn a_file_that_is_not_an_image_exits_two() {
    let (_dir, home, project) = scratch();
    let fake = project.join("fake.png");
    std::fs::write(&fake, "words").unwrap();
    let out = teff(
        &["run", "--image", &fake.display().to_string(), "describe"],
        &home,
        &project,
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("is not a png, jpeg, gif or webp image"),
        "{}",
        text(&out.stderr)
    );
    assert!(!text(&out.stdout).contains("tokens in"));
}

#[test]
fn good_images_reach_the_session_which_has_no_model_here() {
    let (_dir, home, project) = scratch();
    let out = teff(
        &[
            "run",
            "--image",
            &fixture("alpha.png"),
            "--image",
            &fixture("anim.gif"),
            "describe",
        ],
        &home,
        &project,
    );
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(stdout.contains("tokens in 0 out 0"), "{stdout}\n{stderr}");
}

#[test]
fn image_belongs_to_run_only() {
    let (_dir, home, project) = scratch();
    let out = teff(&["--image", &fixture("alpha.png"), "doctor"], &home, &project);
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("unexpected argument '--image'"), "{}", text(&out.stderr));
}
