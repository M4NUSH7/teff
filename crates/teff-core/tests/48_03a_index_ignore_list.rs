//! The index ignore list: working folders skipped by default, `index.exclude`, `!` re-includes, and `is_excluded` agreeing with the walk.

use std::path::Path;
use std::sync::Arc;

use teff_core::index::{CodeIndex, IndexOptions, is_excluded, open_code};
use teff_store::{Db, StorePaths};

fn write(dir: &Path, path: &str, body: &str) {
    let p = dir.join(path);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, body).unwrap();
}

fn options(exclude: &[&str]) -> IndexOptions {
    IndexOptions { exclude: exclude.iter().map(|g| (*g).to_string()).collect(), ..IndexOptions::default() }
}

fn open(dir: &Path, db: &Arc<Db>, exclude: &[&str]) -> CodeIndex {
    CodeIndex::open_with(db.clone(), dir.to_path_buf(), options(exclude)).unwrap()
}

fn fresh_db(dir: &Path) -> Arc<Db> {
    open_code(&StorePaths::at(dir)).unwrap().db
}

/// The paths of `candidates` that hold symbols in `idx`.
fn indexed<'a>(idx: &CodeIndex, candidates: &[&'a str]) -> Vec<&'a str> {
    candidates.iter().copied().filter(|p| !idx.file_symbols(p).unwrap().is_empty()).collect()
}

fn working_folders(dir: &Path) {
    write(dir, ".scratch/a.rs", "pub fn scratch_fn() {}\n");
    write(dir, "evidence/b.rs", "pub fn evidence_fn() {}\n");
    write(dir, "generated/c.rs", "pub fn generated_fn() {}\n");
    write(dir, "src/d.rs", "pub fn source_fn() {}\n");
}

const WORKING: [&str; 4] = [".scratch/a.rs", "evidence/b.rs", "generated/c.rs", "src/d.rs"];

#[test]
fn defaults_skip_working_folders() {
    let dir = tempfile::tempdir().unwrap();
    working_folders(dir.path());
    write(dir.path(), ".teff/e.rs", "pub fn teff_fn() {}\n");
    write(dir.path(), ".cache/f.rs", "pub fn cache_fn() {}\n");
    let idx = open(dir.path(), &fresh_db(dir.path()), &[]);
    idx.rebuild().unwrap();
    assert_eq!(indexed(&idx, &[".scratch/a.rs", ".teff/e.rs", ".cache/f.rs", "evidence/b.rs", "generated/c.rs", "src/d.rs"]), ["src/d.rs"]);
    assert_eq!(idx.indexed_files().unwrap(), 1);
}

#[test]
fn gitignore_and_teffignore_still_apply() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/keep.rs", "pub fn keep() {}\n");
    write(dir.path(), "by_git.rs", "pub fn by_git() {}\n");
    write(dir.path(), "by_teff.rs", "pub fn by_teff() {}\n");
    write(dir.path(), ".gitignore", "by_git.rs\n");
    write(dir.path(), ".teffignore", "by_teff.rs\n");
    let idx = open(dir.path(), &fresh_db(dir.path()), &[]);
    idx.rebuild().unwrap();
    assert_eq!(indexed(&idx, &["src/keep.rs", "by_git.rs", "by_teff.rs"]), ["src/keep.rs"]);
    let opts = options(&[]);
    assert!(is_excluded(dir.path(), "by_git.rs", &opts));
    assert!(is_excluded(dir.path(), "by_teff.rs", &opts));
    assert!(!is_excluded(dir.path(), "src/keep.rs", &opts));
}

#[test]
fn exclude_option_applies() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "legacy/x.rs", "pub fn legacy_fn() {}\n");
    write(dir.path(), "src/d.rs", "pub fn source_fn() {}\n");
    let idx = open(dir.path(), &fresh_db(dir.path()), &["legacy/"]);
    idx.rebuild().unwrap();
    assert_eq!(indexed(&idx, &["legacy/x.rs", "src/d.rs"]), ["src/d.rs"]);
    assert!(is_excluded(dir.path(), "legacy/x.rs", &options(&["legacy/"])));
    assert!(!is_excluded(dir.path(), "legacy/x.rs", &options(&[])));
}

#[test]
fn bang_reincludes_a_default() {
    let dir = tempfile::tempdir().unwrap();
    working_folders(dir.path());
    let plain = open(dir.path(), &fresh_db(dir.path()), &[]);
    plain.rebuild().unwrap();
    assert!(plain.file_symbols("evidence/b.rs").unwrap().is_empty(), "the default drops evidence/");
    assert!(is_excluded(dir.path(), "evidence/b.rs", &options(&[])));

    let again = tempfile::tempdir().unwrap();
    working_folders(again.path());
    let idx = open(again.path(), &fresh_db(again.path()), &["!evidence/"]);
    idx.rebuild().unwrap();
    assert_eq!(indexed(&idx, &WORKING), ["evidence/b.rs", "src/d.rs"]);
    assert!(!is_excluded(again.path(), "evidence/b.rs", &options(&["!evidence/"])));
    assert!(is_excluded(again.path(), "generated/c.rs", &options(&["!evidence/"])));
}

#[test]
fn is_excluded_matches_the_walk() {
    let dir = tempfile::tempdir().unwrap();
    working_folders(dir.path());
    write(dir.path(), "legacy/x.rs", "pub fn legacy_fn() {}\n");
    write(dir.path(), "target/t.rs", "pub fn target_fn() {}\n");
    write(dir.path(), "docs/in_git.rs", "pub fn in_git() {}\n");
    write(dir.path(), "src/nested/deep.rs", "pub fn deep() {}\n");
    write(dir.path(), ".gitignore", "docs/\n");
    let paths = [
        ".scratch/a.rs",
        "evidence/b.rs",
        "generated/c.rs",
        "src/d.rs",
        "legacy/x.rs",
        "target/t.rs",
        "docs/in_git.rs",
        "src/nested/deep.rs",
    ];
    for exclude in [&[][..], &["legacy/"][..], &["!evidence/", "legacy/"][..]] {
        let db_dir = tempfile::tempdir().unwrap();
        let idx = open(dir.path(), &fresh_db(db_dir.path()), exclude);
        idx.rebuild().unwrap();
        let opts = options(exclude);
        for path in paths {
            let walked = !idx.file_symbols(path).unwrap().is_empty();
            assert_eq!(is_excluded(dir.path(), path, &opts), !walked, "{path} with exclude {exclude:?}");
        }
    }
}

#[test]
fn tightening_shrinks_the_store() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "legacy/x.rs", "pub fn legacy_fn() {}\n");
    write(dir.path(), "src/d.rs", "pub fn source_fn() {}\n");
    let db = fresh_db(dir.path());
    let wide = open(dir.path(), &db, &[]);
    wide.rebuild().unwrap();
    assert_eq!(indexed(&wide, &["legacy/x.rs", "src/d.rs"]), ["legacy/x.rs", "src/d.rs"]);

    let tight = open(dir.path(), &db, &["legacy/"]);
    tight.ensure().unwrap();
    assert!(tight.file_symbols("legacy/x.rs").unwrap().is_empty(), "the excluded folder's symbols are gone");
    assert_eq!(tight.indexed_files().unwrap(), 1);
    assert!(is_excluded(dir.path(), "legacy/x.rs", &options(&["legacy/"])));
}

#[test]
fn plain_project_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "lib.rs", "pub fn root_fn() {}\n");
    write(dir.path(), "src/a.rs", "pub fn a() {}\n");
    write(dir.path(), "src/b/c.rs", "pub fn c() {}\n");
    write(dir.path(), "tests/t.rs", "pub fn t() {}\n");
    write(dir.path(), "README.md", "# not code\n");
    let idx = open(dir.path(), &fresh_db(dir.path()), &[]);
    idx.rebuild().unwrap();
    let all = ["lib.rs", "src/a.rs", "src/b/c.rs", "tests/t.rs", "README.md"];
    // The stored list: the file set of this fixture before the ignore list changed.
    assert_eq!(indexed(&idx, &all), ["lib.rs", "src/a.rs", "src/b/c.rs", "tests/t.rs"]);
    assert_eq!(idx.indexed_files().unwrap(), 4);
    for path in &all[..4] {
        assert!(!is_excluded(dir.path(), path, &options(&[])), "{path}");
    }
}
