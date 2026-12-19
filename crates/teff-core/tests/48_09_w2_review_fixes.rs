//! Review fixes of the second navigation wave: typed ids in the ambiguous list, git asked only where it can answer.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use teff_core::index::{CodeIndex, open_code};
use teff_core::index::parse_cache::ParseCache;
use teff_core::protocol::ToolStatus;
use teff_core::tool::ToolProvider;
use teff_store::StorePaths;
use tools_common::*;

const A: &str = "pub fn alpha() {\n    beta();\n}\n\npub fn beta() {}\n";
const B: &str = "pub fn gamma() {\n    alpha();\n}\n";

fn git_ok(root: &Path, args: &[&str]) {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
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

/// An index over `root` with its own database and the given parse cache.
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

#[tokio::test]
async fn ambiguous_list_shows_typed_ids() {
    let env = Env::new();
    for i in 0..3 {
        env.write(&format!("src/twin_{i}.rs"), "pub fn twin() {}\n");
    }
    let index = Arc::new(CodeIndex::open(env.code_db(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    index.set_typed_ids(true);
    let builtin = env.provider(env.no_rtk(), &[]);
    builtin.set_nav_tools(true);
    let read = tool(&builtin.tools(&session_agent()), "read");
    let mut cx = env.cx("c1");
    cx.index = Some(index.clone());

    let out = run(&read, json!({"symbol": "twin"}), &cx).await;

    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    let found = index.resolve_name("twin").unwrap();
    assert_eq!(found.len(), 3);
    for s in found {
        let listed = format!("  sym:{}", s.id.0);
        assert!(out.content.lines().any(|l| l.ends_with(&listed)), "{listed} in {}", out.content);
    }
}

#[test]
fn edit_turn_builds_no_blob_map() {
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    let (cache, _cache_dir) = new_cache();
    let (index, _keep) = index_over(&root, &cache);
    index.rebuild().unwrap();
    let built = index.blob_maps_built();

    write(&root, "src/a.rs", "pub fn alpha_edited_in_the_session() {}\n");
    index.mark_dirty("src/a.rs").unwrap();
    index.reconcile().unwrap();
    assert_eq!(index.blob_maps_built(), built, "an edited file takes its hash from the file");
    assert!(!index.find("alpha_edited_in_the_session", 1).unwrap().is_empty());

    write(&root, "src/new.rs", "pub fn fresh_from_the_session() {}\n");
    index.mark_dirty("src/new.rs").unwrap();
    index.reconcile().unwrap();
    assert_eq!(index.blob_maps_built(), built, "a file the session created asks git nothing");
    assert!(!index.find("fresh_from_the_session", 1).unwrap().is_empty());
}

#[test]
fn touch_of_an_unread_file_asks_git() {
    let Some(dir) = repo() else { return };
    let (cache, _cache_dir) = new_cache();
    let (index, _keep) = index_over(&root_of(&dir), &cache);
    assert!(index.touch("src/a.rs").unwrap());
    assert_eq!(index.blob_maps_built(), 1, "a file with no row may take its hash from git");
}

#[test]
fn not_a_repository_builds_no_git_map() {
    let plain = tempfile::tempdir().unwrap();
    write(plain.path(), "src/a.rs", A);
    write(plain.path(), "src/b.rs", B);
    let (cache, _cache_dir) = new_cache();
    let (index, _keep) = index_over(plain.path(), &cache);
    index.set_is_git(false);
    index.rebuild().unwrap();
    assert_eq!(index.files_read(), 2);
    assert_eq!(index.blob_maps_built(), 0);

    // A warm cache over files git could vouch for: a handle told there is no repository still reads them.
    let Some(dir) = repo() else { return };
    let root = root_of(&dir);
    let (first, _keep_first) = index_over(&root, &cache);
    first.rebuild().unwrap();
    let (second, _keep_second) = index_over(&root, &cache);
    second.set_is_git(false);
    second.rebuild().unwrap();
    assert_eq!(second.files_read(), 2);
    assert_eq!(second.blob_maps_built(), 0);
}
