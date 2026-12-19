//! Content hashes from git: the map of clean tracked files, and a build that uses it without reading them or changing its rows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use teff_core::git::Git;
use teff_core::index::gitblob::tracked_clean;
use teff_core::index::parse_cache::{EXTRACTOR_VERSION, ParseCache, key};
use teff_core::index::{CodeIndex, Lang, open_code};
use teff_core::sha::sha256_hex;
use teff_store::{ProjectRef, StorePaths};

const A: &str = "pub fn alpha() {\n    beta();\n}\n\npub fn beta() {}\n";
const B: &str = "pub fn gamma() {\n    alpha();\n}\n";
const C: &str = "pub fn delta() {}\n";

fn git(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git").arg("-C").arg(root).args(args).output().expect("run git")
}

fn git_ok(root: &Path, args: &[&str]) -> String {
    let out = git(root, args);
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// A repository on `main` with `src/a.rs` and `src/b.rs` committed; `None` when git cannot run here.
fn repo() -> Option<tempfile::TempDir> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    match Command::new("git").arg("-C").arg(&root).args(["init", "-b", "main"]).output() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skip: git absent");
            return None;
        }
        Err(e) => panic!("git init: {e}"),
        Ok(out) => assert!(out.status.success(), "git init: {}", String::from_utf8_lossy(&out.stderr)),
    }
    for (name, value) in [("user.name", "Test"), ("user.email", "test@example.invalid"), ("core.autocrlf", "false"), ("commit.gpgsign", "false")] {
        git_ok(&root, &["config", name, value]);
    }
    write(&root, "src/a.rs", A);
    write(&root, "src/b.rs", B);
    git_ok(&root, &["add", "."]);
    git_ok(&root, &["commit", "-m", "chore: initial"]);
    Some(dir)
}

fn root_of(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("repo")
}

fn handle(root: &Path) -> Git {
    let project = ProjectRef { id: "00000000".into(), name: "repo".into(), root: root.to_path_buf(), is_git: true };
    Git::open(root, &project).expect("a git project")
}

fn blob(root: &Path, rel: &str) -> String {
    git_ok(root, &["rev-parse", &format!("HEAD:{rel}")])
}

fn map_of(entries: &[(&str, String)]) -> HashMap<String, String> {
    entries.iter().map(|(path, id)| ((*path).to_string(), id.clone())).collect()
}

/// An index over `root` with its own database, as another project of the library would have.
fn index_over(root: &Path, cache: &Arc<ParseCache>) -> (CodeIndex, tempfile::TempDir) {
    let store = tempfile::tempdir().unwrap();
    let db = open_code(&StorePaths::at(store.path())).unwrap().db;
    let index = CodeIndex::open(db, root.to_path_buf()).unwrap();
    index.set_view(0);
    index.set_parse_cache(cache.clone());
    (index, store)
}

fn new_cache() -> (Arc<ParseCache>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    (Arc::new(ParseCache::open(&dir.path().join("parse-cache.db")).unwrap()), dir)
}

/// A second checkout of `origin`, as a fresh clone or a new worktree would be.
fn clone_of(origin: &Path, dir: &tempfile::TempDir) -> PathBuf {
    let copy = dir.path().join("clone");
    let out = Command::new("git").args(["clone", "--quiet", "-c", "core.autocrlf=false"]).arg(origin).arg(&copy).output().expect("run git");
    assert!(out.status.success(), "git clone: {}", String::from_utf8_lossy(&out.stderr));
    copy
}

#[tokio::test]
async fn tracked_clean_lists_blobs() {
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    let map = tracked_clean(&handle(&root), &root).await.expect("a repository gives a map");
    assert_eq!(map, map_of(&[("src/a.rs", blob(&root, "src/a.rs")), ("src/b.rs", blob(&root, "src/b.rs"))]));
}

#[tokio::test]
async fn modified_file_is_dropped() {
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    write(&root, "src/a.rs", "pub fn alpha_changed_in_the_working_copy() {}\n");
    let map = tracked_clean(&handle(&root), &root).await.expect("a repository gives a map");
    assert_eq!(map, map_of(&[("src/b.rs", blob(&root, "src/b.rs"))]));
}

#[tokio::test]
async fn untracked_file_is_absent() {
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    write(&root, "src/new.rs", "pub fn fresh() {}\n");
    let map = tracked_clean(&handle(&root), &root).await.expect("a repository gives a map");
    assert!(!map.contains_key("src/new.rs"), "{map:?}");
    assert_eq!(map, map_of(&[("src/a.rs", blob(&root, "src/a.rs")), ("src/b.rs", blob(&root, "src/b.rs"))]));
}

#[tokio::test]
async fn not_a_repository_is_none() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/a.rs", A);
    assert_eq!(tracked_clean(&handle(dir.path()), dir.path()).await, None);
}

#[tokio::test]
async fn conflict_and_symlink_dropped() {
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    write(&root, "keep.rs", "pub fn keep() {}\n");
    write(&root, "conflict.rs", "base\n");
    git_ok(&root, &["add", "keep.rs", "conflict.rs"]);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("keep.rs", root.join("link.rs")).unwrap();
        git_ok(&root, &["add", "link.rs"]);
    }
    #[cfg(not(unix))]
    {
        // No symlink without privileges: an index entry of mode 120000 stands for it.
        let target = dir.path().join("target.txt");
        std::fs::write(&target, "keep.rs").unwrap();
        let id = git_ok(&root, &["hash-object", "-w", &target.to_string_lossy()]);
        git_ok(&root, &["update-index", "--add", "--cacheinfo", &format!("120000,{id},link.rs")]);
    }
    git_ok(&root, &["commit", "-m", "chore: more files"]);
    // The same line changed on two branches: merging leaves `conflict.rs` with stages 1, 2 and 3.
    git_ok(&root, &["checkout", "-b", "side"]);
    write(&root, "conflict.rs", "side\n");
    git_ok(&root, &["add", "conflict.rs"]);
    git_ok(&root, &["commit", "-m", "side change"]);
    git_ok(&root, &["checkout", "main"]);
    write(&root, "conflict.rs", "main\n");
    git_ok(&root, &["add", "conflict.rs"]);
    git_ok(&root, &["commit", "-m", "main change"]);
    assert!(!git(&root, &["merge", "--no-edit", "side"]).status.success(), "the merge conflicts");
    let staged = git_ok(&root, &["ls-files", "-s"]);
    assert!(staged.lines().any(|l| l.starts_with("120000 ")), "a symlink entry is in the index: {staged}");
    assert!(staged.lines().any(|l| l.contains(" 2\tconflict.rs")), "a stage-2 entry is in the index: {staged}");

    let map = tracked_clean(&handle(&root), &root).await.expect("a repository gives a map");
    assert!(!map.contains_key("link.rs"), "{map:?}");
    assert!(!map.contains_key("conflict.rs"), "{map:?}");
    assert_eq!(map.get("keep.rs"), Some(&blob(&root, "keep.rs")), "{map:?}");
}

#[test]
fn warm_clone_reads_no_tracked_file() {
    let Some(dir) = repo() else { return };
    let origin = root_of(&dir);
    let (cache, _cache_dir) = new_cache();
    let (first, _keep_first) = index_over(&origin, &cache);
    first.rebuild().unwrap();
    assert_eq!(first.files_read(), 2, "a cold cache reads every file");

    let copies = tempfile::tempdir().unwrap();
    let copy = clone_of(&origin, &copies);
    let (second, _keep_second) = index_over(&copy, &cache);
    second.rebuild().unwrap();
    assert_eq!(second.files_read(), 0, "the clean tracked files of a warm clone are not read");
    assert_eq!(second.files_parsed(), 0);
    assert!(!second.find("gamma", 1).unwrap().is_empty(), "the rows are there");
}

#[test]
fn modified_file_is_read_and_parsed() {
    let Some(dir) = repo() else { return };
    let origin = root_of(&dir);
    let (cache, _cache_dir) = new_cache();
    let (first, _keep_first) = index_over(&origin, &cache);
    first.rebuild().unwrap();

    let copies = tempfile::tempdir().unwrap();
    let copy = clone_of(&origin, &copies);
    let edited = "pub fn gamma_renamed_in_the_clone() {\n    alpha();\n}\n";
    write(&copy, "src/b.rs", edited);
    let new_key = key(EXTRACTOR_VERSION, Lang::Rust, &sha256_hex(edited.as_bytes()));
    assert_eq!(cache.get(&new_key), None, "the edited content was never cached");

    let (second, _keep_second) = index_over(&copy, &cache);
    second.rebuild().unwrap();
    assert_eq!(second.files_read(), 1, "only the edited file is read");
    assert_eq!(second.files_parsed(), 1, "and parsed");
    assert!(cache.get(&new_key).is_some(), "its entry is new in the cache");
    assert!(!second.find("gamma_renamed_in_the_clone", 1).unwrap().is_empty());
    let edited_blob = git_ok(&copy, &["hash-object", "src/b.rs"]);
    assert_eq!(cache.lookup(&edited_blob), None, "a file git does not call clean gets no blob link");
}

#[test]
fn results_equal_with_and_without_map() {
    let Some(dir) = repo() else { return };
    let origin = root_of(&dir);
    write(&origin, "src/c.rs", C);
    git_ok(&origin, &["add", "src/c.rs"]);
    git_ok(&origin, &["commit", "-m", "feat: a third file"]);
    let (cache, _cache_dir) = new_cache();
    let (first, _keep_first) = index_over(&origin, &cache);
    first.rebuild().unwrap();

    let copies = tempfile::tempdir().unwrap();
    let with_map_root = clone_of(&origin, &copies);
    let (with_map, _keep_map) = index_over(&with_map_root, &cache);
    with_map.rebuild().unwrap();
    assert_eq!(with_map.files_read(), 0, "the build under comparison used the map");

    // The same files in a folder git knows nothing about: no map, no cache.
    let plain = tempfile::tempdir().unwrap();
    for (rel, body) in [("src/a.rs", A), ("src/b.rs", B), ("src/c.rs", C)] {
        write(plain.path(), rel, body);
    }
    let store = tempfile::tempdir().unwrap();
    let db = open_code(&StorePaths::at(store.path())).unwrap().db;
    let without_map = CodeIndex::open(db, plain.path().to_path_buf()).unwrap();
    without_map.rebuild().unwrap();
    assert_eq!(without_map.files_read(), 3);

    assert_eq!(with_map.dump().unwrap(), without_map.dump().unwrap());
    assert_eq!(with_map.reference_dump().unwrap(), with_map.dump().unwrap(), "the full algorithm agrees");
}

#[test]
fn map_built_once_per_build() {
    let Some(dir) = repo() else { return };
    let origin = root_of(&dir);
    write(&origin, "src/c.rs", C);
    git_ok(&origin, &["add", "src/c.rs"]);
    git_ok(&origin, &["commit", "-m", "feat: a third file"]);
    let (cache, _cache_dir) = new_cache();
    let (index, _keep) = index_over(&origin, &cache);
    assert_eq!(index.blob_maps_built(), 0);
    index.rebuild().unwrap();
    assert_eq!(index.blob_maps_built(), 1, "one map for a build of three files, not one per file");
    index.rebuild().unwrap();
    assert_eq!(index.blob_maps_built(), 2, "one more for the next build");
}
