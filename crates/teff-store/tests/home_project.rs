use std::path::Path;
use std::process::Command;

use teff_store::{TeffHome, new_id, project};

const CHILD_EXPECT: &str = "TEFF_STORE_TEST_EXPECT_ROOT";

/// Runs itself in a child process with `TEFF_HOME` set, since tests may not mutate the
/// environment of their own process.
#[test]
fn resolve_honours_teff_home() {
    if let Some(expected) = std::env::var_os(CHILD_EXPECT) {
        assert_eq!(TeffHome::resolve().unwrap().root(), Path::new(&expected));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["resolve_honours_teff_home", "--exact", "--test-threads=1"])
        .env("TEFF_HOME", dir.path())
        .env(CHILD_EXPECT, dir.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn ensure_creates_the_layout_and_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let home = TeffHome::at(dir.path().join(".teff"));
    home.ensure().unwrap();
    home.ensure().unwrap();
    let mut names: Vec<String> = std::fs::read_dir(home.root())
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            assert!(e.file_type().unwrap().is_dir(), "ensure wrote a file");
            e.file_name().to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "agents", "bin", "cache", "hooks", "library", "logs", "skills"
        ]
    );
    for sub in [
        home.bin(),
        home.skills(),
        home.agents(),
        home.hooks(),
        home.library(),
        home.cache(),
        home.logs(),
    ] {
        assert_eq!(std::fs::read_dir(sub).unwrap().count(), 0);
    }
    assert_eq!(home.config_toml(), home.root().join("config.toml"));
    assert_eq!(home.workflow_json(), home.root().join("workflow.json"));
    assert!(!home.config_toml().exists());
}

#[test]
fn discover_finds_a_git_directory() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("My Repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join("src").join("deep")).unwrap();
    let p = project::discover(&repo.join("src").join("deep")).unwrap();
    let root = project::canonical(&repo).unwrap();
    assert!(p.is_git);
    assert_eq!(p.root, root);
    assert_eq!(p.name, "my-repo");
    assert_eq!(p.id, project::project_id(&root));
    assert_eq!(p.folder_name(), format!("my-repo-{}", p.id));
    assert!(!p.root.to_string_lossy().starts_with(r"\\?\"));
}

#[test]
fn discover_finds_a_git_file() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("wt");
    std::fs::create_dir_all(wt.join("a")).unwrap();
    std::fs::write(wt.join(".git"), "gitdir: /elsewhere/.git/worktrees/wt\n").unwrap();
    let p = project::discover(&wt.join("a")).unwrap();
    assert!(p.is_git);
    assert_eq!(p.root, project::canonical(&wt).unwrap());
}

#[test]
fn discover_falls_back_to_the_launch_dir() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain").join("sub");
    std::fs::create_dir_all(&plain).unwrap();
    let p = project::discover(&plain).unwrap();
    assert!(!p.is_git);
    assert_eq!(p.root, project::canonical(&plain).unwrap());
    assert_eq!(p.name, "sub");
    // Same input, same id.
    assert_eq!(project::discover(&plain).unwrap().id, p.id);
}

#[test]
fn project_id_is_pinned() {
    assert_eq!(
        project::project_id(Path::new(r"C:\Users\dev\repo")),
        "84974bab"
    );
}

#[test]
fn new_ids_sort_in_creation_order() {
    let ids: Vec<String> = (0..2000).map(|_| new_id()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted);
    for id in &ids {
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
}
