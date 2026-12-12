//! `teff projects` prints ids as `proj:<id>` and every command that takes a project accepts the prefixed id.

mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use teff_core::config::TeffHome;
use teff_store::{Library, ProjectRef};

/// The list header as the binary prints it, with the ID column 13 wide.
const HEADER: &str = "NAME                 ID            LAST OPENED              EXISTS   PATH";

/// The start of the row of the project registered below: its name in 20 columns, then the prefixed id in 13.
const ROW_START: &str = "test-proj            proj:abcdef12 ";

/// A home with one registered project named `test-proj` under the id `abcdef12`.
fn registered() -> (tempfile::TempDir, tempfile::TempDir, TeffHome) {
    let temp_home = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(temp_home.path());
    home.ensure().expect("ensure home");
    let proj_dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(proj_dir.path().join(".git")).expect("mkdir .git");
    let proj_ref = ProjectRef {
        id: "abcdef12".to_string(),
        name: "test-proj".to_string(),
        root: proj_dir.path().to_path_buf(),
        is_git: true,
    };
    Library::open(&home).expect("open library").touch(&proj_ref).expect("touch project");
    (temp_home, proj_dir, home)
}

/// `teff projects rm <project>` with `y` on its standard input.
fn rm_confirmed(project: &str, teff_home: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let mut child = cmd
        .args(["projects", "rm", project])
        .env("TEFF_HOME", teff_home)
        .env("HOME", teff_home.join("user"))
        .env("USERPROFILE", teff_home.join("user"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(b"y\n");
    }
    child.wait_with_output().expect("wait")
}

#[test]
fn projects_list_prints_prefixed_ids() {
    let (temp_home, _proj_dir, _home) = registered();
    let out = common::run_teff(&["projects", "list"], temp_home.path(), &[]);
    assert!(out.status.success(), "{}", common::stderr(&out));
    let text = common::stdout(&out);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some(HEADER), "{text}");
    let row = lines.next().unwrap_or_default();
    assert!(row.starts_with(ROW_START), "{text}");
    assert!(!text.contains(" abcdef12 "), "the bare id is gone from the list: {text}");
}

#[test]
fn rm_and_relink_accept_the_prefix() {
    let (temp_home, _proj_dir, home) = registered();
    let new_repo = temp_home.path().join("relinked-repo");
    fs::create_dir_all(&new_repo).expect("create relinked dir");
    let new_path = new_repo.to_string_lossy().to_string();

    let relink = common::run_teff(&["projects", "relink", "proj:abcdef12", &new_path], temp_home.path(), &[]);
    assert!(relink.status.success(), "relink: {}", common::stderr(&relink));
    let row = Library::open(&home)
        .expect("open library")
        .list()
        .expect("list")
        .into_iter()
        .find(|p| p.name == "relinked-repo")
        .expect("the relinked project is listed under its new name");
    let typed = format!("proj:{}", row.id);
    assert!(common::stdout(&relink).contains(&format!("(id: {typed})")), "{}", common::stdout(&relink));

    let export_dir = tempfile::tempdir().expect("tempdir");
    let export = common::run_teff(
        &["projects", "export", &typed, "--out", &export_dir.path().to_string_lossy()],
        temp_home.path(),
        &[],
    );
    assert!(export.status.success(), "export: {}", common::stderr(&export));
    assert!(common::stdout(&export).contains(&format!("({typed})")), "{}", common::stdout(&export));

    let rm = rm_confirmed(&typed, temp_home.path());
    assert!(rm.status.success(), "rm: {}", common::stderr(&rm));
    assert!(common::stdout(&rm).contains(&format!("({typed})")), "{}", common::stdout(&rm));
    assert!(Library::open(&home).expect("open library").get(&row.id).expect("get").is_none(), "the project is gone");
    assert!(new_repo.exists(), "the repository is not touched");
}
