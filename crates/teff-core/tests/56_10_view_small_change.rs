//! A small change to a git checkout updates its view in place and leaves the rows a full build would write.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use teff_core::index::{CodeIndex, IndexOptions, view};
use teff_store::{Db, StoreKind, StorePaths};

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn same_as_full(index: &CodeIndex, step: &str) {
    assert_eq!(index.dump().unwrap(), index.reference_dump().unwrap(), "{step}");
}

#[test]
fn one_changed_added_or_removed_file_keeps_the_rows_of_a_full_build() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("lib.rs"), "mod a;\nmod b;\n\npub fn top() {\n    a::one();\n    b::two();\n}\n").unwrap();
    std::fs::write(root.join("a.rs"), "pub fn one() {}\n").unwrap();
    std::fs::write(root.join("b.rs"), "pub fn two() {\n    crate::a::one();\n}\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);

    let store = tmp.path().join("store");
    let code = Arc::new(Db::open_as(&StorePaths::at(&store).code_db(), StoreKind::Code).unwrap());
    let index = CodeIndex::open(code, root.clone()).unwrap();
    index.ensure().unwrap();
    same_as_full(&index, "first build");

    std::fs::write(root.join("a.rs"), "pub fn one() {\n    helper();\n}\n\nfn helper() {}\n").unwrap();
    view::reconcile(&index).unwrap();
    same_as_full(&index, "one file edited");

    std::fs::write(root.join("c.rs"), "pub fn three() {\n    crate::b::two();\n}\n").unwrap();
    view::reconcile(&index).unwrap();
    same_as_full(&index, "one file added");

    std::fs::remove_file(root.join("b.rs")).unwrap();
    view::reconcile(&index).unwrap();
    same_as_full(&index, "one file removed");
}

/// `(path, rowid, indexed_at)` of the files the view holds, without the named one.
fn rows_without(code: &Db, skip: &'static str) -> Vec<(String, i64, i64)> {
    code.read(move |c| {
        let mut stmt = c.prepare("SELECT path, rowid, indexed_at FROM index_files WHERE path <> ?1 ORDER BY path")?;
        let rows = stmt
            .query_map([skip], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[test]
fn one_changed_file_leaves_the_rows_of_the_other_files_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.rs"), "pub fn one() {}\n").unwrap();
    for i in 0..20 {
        std::fs::write(root.join(format!("other{i}.rs")), format!("pub fn other{i}() {{}}\n")).unwrap();
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.path().join("store")).code_db(), StoreKind::Code).unwrap());
    let index = CodeIndex::open(code.clone(), root.clone()).unwrap();
    index.ensure().unwrap();
    let before = rows_without(&code, "a.rs");
    assert_eq!(before.len(), 20);

    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(root.join("a.rs"), "pub fn one() {}\n\npub fn more() {}\n").unwrap();
    view::reconcile(&index).unwrap();
    assert_eq!(rows_without(&code, "a.rs"), before, "only the changed file is written again");
    same_as_full(&index, "one file edited beside twenty others");
}

#[test]
fn a_small_change_after_new_index_options_replaces_the_rows_of_every_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.rs"), "pub fn one() {}\n").unwrap();
    std::fs::write(root.join("b.rs"), "pub fn two() {}\n").unwrap();
    std::fs::write(root.join("c.py"), "def three():\n    pass\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.path().join("store")).code_db(), StoreKind::Code).unwrap());
    CodeIndex::open(code.clone(), root.clone()).unwrap().ensure().unwrap();

    let exclude = IndexOptions { exclude: vec!["b.rs".into()], ..IndexOptions::default() };
    let languages = IndexOptions { languages: vec!["rust".into()], ..IndexOptions::default() };
    for (step, opts, gone) in [("exclude", exclude, "b.rs"), ("languages", languages, "c.py")] {
        let index = CodeIndex::open_with(code.clone(), root.clone(), opts).unwrap();
        std::fs::write(root.join("a.rs"), format!("pub fn one() {{}}\n\npub fn {step}() {{}}\n")).unwrap();
        view::reconcile(&index).unwrap();
        assert!(!index.is_indexed(gone).unwrap(), "{step}");
        assert!(rows_without(&code, "a.rs").iter().all(|(path, _, _)| path != gone), "{step}: {gone} still has a row");
        same_as_full(&index, step);
    }
}
