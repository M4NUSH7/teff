use std::sync::Arc;

use teff_core::index::CodeIndex;
use teff_store::Db;

fn index_files(files: &[(&str, &str)]) -> (tempfile::TempDir, CodeIndex) {
    let dir = tempfile::tempdir().unwrap();
    for (path, src) in files {
        let p = dir.path().join(path);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, src).unwrap();
    }
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let idx = CodeIndex::open(Arc::new(db), dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    (dir, idx)
}

#[test]
fn index_pinned_id_for_known_key() {
    let (_dir, idx) = index_files(&[(
        "src/lib.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )]);
    let add = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "add")
        .unwrap();
    assert_eq!(add.id.0, "nt5vg7eq");
}

#[test]
fn index_id_survives_body_edit_and_line_insert() {
    let (dir, idx) = index_files(&[(
        "src/lib.rs",
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )]);
    let before = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "add")
        .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "// header\npub fn add(a: i32, b: i32) -> i32 {\n    a + b + 1\n}\n",
    )
    .unwrap();
    idx.mark_dirty("src/lib.rs").unwrap();
    idx.reconcile().unwrap();
    let after = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "add")
        .unwrap();
    assert_eq!(before.id, after.id);
    assert_eq!(after.start_line, 2);
}

#[test]
fn index_duplicate_keys_get_n_suffix() {
    let src = "pub fn f() {}\npub fn f() {}\n";
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let fs: Vec<_> = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .filter(|s| s.name == "f")
        .collect();
    assert_eq!(fs.len(), 2);
    assert_ne!(fs[0].id, fs[1].id);
}
