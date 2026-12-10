use std::sync::Arc;

use teff_core::index::{CodeIndex, DEFAULT_EXCLUDES, walker};
use teff_store::Db;

fn open_tree(dir: &std::path::Path) -> CodeIndex {
    let db = Db::open(&dir.join("teff.db")).unwrap();
    let idx = CodeIndex::open(Arc::new(db), dir.to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    idx
}

fn write(dir: &std::path::Path, path: &str, body: &str) {
    let p = dir.join(path);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

#[test]
fn index_nested_gitignore_with_negation() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "keep.ts", "export function keep() {}\n");
    write(dir.path(), "skip.ts", "export function skip() {}\n");
    write(
        dir.path(),
        "inner/skip.ts",
        "export function innerSkip() {}\n",
    );
    write(
        dir.path(),
        "inner/keep.ts",
        "export function innerKeep() {}\n",
    );
    write(dir.path(), "inner/.gitignore", "skip.ts\n");
    write(dir.path(), ".gitignore", "*.ts\n!keep.ts\n!inner/\n");
    let idx = open_tree(dir.path());
    assert!(
        idx.file_symbols("keep.ts")
            .unwrap()
            .iter()
            .any(|s| s.name == "keep")
    );
    assert!(idx.file_symbols("skip.ts").unwrap().is_empty());
    assert!(
        idx.file_symbols("inner/keep.ts")
            .unwrap()
            .iter()
            .any(|s| s.name == "innerKeep")
    );
    assert!(idx.file_symbols("inner/skip.ts").unwrap().is_empty());
}

#[test]
fn index_teffignore_wins_over_gitignore_negation() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ignored/keep.rs", "pub fn keep() {}\n");
    write(dir.path(), "ignored/.gitignore", "*\n!keep.rs\n");
    write(dir.path(), ".teffignore", "ignored/keep.rs\n");
    let idx = open_tree(dir.path());
    assert!(idx.file_symbols("ignored/keep.rs").unwrap().is_empty());
    assert!(!idx.included("ignored/keep.rs"));
}

#[test]
fn index_default_exclusions_and_size_and_minified() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/ok.rs", "pub fn ok() {}\n");
    write(dir.path(), "target/lib.rs", "pub fn skipped() {}\n");
    write(dir.path(), "node_modules/x.js", "export function x() {}\n");
    write(dir.path(), "src/foo.min.js", "export function min() {}\n");
    let big = "a".repeat(1024 * 1024 + 8);
    write(
        dir.path(),
        "src/huge.rs",
        &format!("pub fn huge() {{ let _ = \"{big}\"; }}\n"),
    );
    let long = "x".repeat(1001);
    write(
        dir.path(),
        "src/mini.rs",
        &format!("{long}\npub fn m() {{}}\n"),
    );
    let idx = open_tree(dir.path());
    assert!(
        idx.file_symbols("src/ok.rs")
            .unwrap()
            .iter()
            .any(|s| s.name == "ok")
    );
    assert!(idx.file_symbols("target/lib.rs").unwrap().is_empty());
    assert!(idx.file_symbols("node_modules/x.js").unwrap().is_empty());
    assert!(idx.file_symbols("src/foo.min.js").unwrap().is_empty());
    assert!(idx.file_symbols("src/huge.rs").unwrap().is_empty());
    assert!(idx.file_symbols("src/mini.rs").unwrap().is_empty());
}

#[test]
fn index_walker_and_default_excludes_are_public() {
    assert!(DEFAULT_EXCLUDES.contains(&"target/"));
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/a.rs", "pub fn a() {}\n");
    write(dir.path(), "target/x.rs", "pub fn x() {}\n");
    let seen: Vec<_> = walker(dir.path())
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.path().file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(seen.iter().any(|n| n == "a.rs"), "{seen:?}");
    assert!(!seen.iter().any(|n| n == "x.rs"), "{seen:?}");
}

#[test]
fn index_works_without_a_git_folder() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!dir.path().join(".git").exists());
    write(dir.path(), "src/a.rs", "pub fn a() {}\n");
    write(dir.path(), ".gitignore", "skip.rs\n");
    write(dir.path(), "skip.rs", "pub fn skip() {}\n");
    let idx = open_tree(dir.path());
    assert!(
        idx.file_symbols("src/a.rs")
            .unwrap()
            .iter()
            .any(|s| s.name == "a")
    );
    assert!(idx.file_symbols("skip.rs").unwrap().is_empty());
}
