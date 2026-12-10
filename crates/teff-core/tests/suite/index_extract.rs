use std::sync::Arc;

use teff_core::index::{CodeIndex, Lang, SymbolKind};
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

fn fixture_index(rel: &str) -> (tempfile::TempDir, CodeIndex) {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/index")
        .join(rel);
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&src, dir.path());
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let idx = CodeIndex::open(Arc::new(db), dir.path().to_path_buf()).unwrap();
    idx.rebuild().unwrap();
    (dir, idx)
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn index_rust_fixture_extracts_names_kinds_export_and_lines() {
    let (_dir, idx) = fixture_index("rust");
    let add = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "add")
        .expect("add");
    assert_eq!(add.kind, SymbolKind::Function);
    assert_eq!(add.qualified, "add");
    assert!(add.exported);
    assert_eq!(add.start_line, 3);
    assert!(add.end_line >= add.start_line);
    assert!(!add.signature.contains('{'));
    assert!(add.signature.len() <= 200);

    let mul = idx
        .file_symbols("src/math.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "mul")
        .unwrap();
    assert!(mul.exported);
    let helper = idx
        .file_symbols("src/math.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "private_helper")
        .unwrap();
    assert!(!helper.exported);

    let hidden = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "hidden")
        .unwrap();
    assert_eq!(hidden.qualified, "inner::hidden");
    assert_eq!(hidden.lang, Lang::Rust);
}

#[test]
fn index_typescript_fixture_extracts() {
    let (_dir, idx) = fixture_index("typescript");
    let login = idx
        .file_symbols("src/auth.ts")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "login")
        .unwrap();
    assert_eq!(login.kind, SymbolKind::Function);
    assert!(login.exported);
    let sign = idx
        .file_symbols("src/auth.ts")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "sign")
        .unwrap();
    assert!(!sign.exported);
    let rotate = idx
        .file_symbols("src/refresh.ts")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "rotate")
        .unwrap();
    assert!(rotate.exported);
    assert!(!rotate.signature.contains('{'));
}

#[test]
fn index_tsx_javascript_python_go_fixtures_extract() {
    let (_d, tsx) = fixture_index("tsx");
    let app = tsx
        .file_symbols("src/app.tsx")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "App")
        .unwrap();
    assert_eq!(app.lang, Lang::Tsx);
    assert!(app.exported);

    let (_d, js) = fixture_index("javascript");
    let run = js
        .file_symbols("src/main.js")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "run")
        .unwrap();
    assert_eq!(run.lang, Lang::JavaScript);
    assert!(run.exported);

    let (_d, py) = fixture_index("python");
    let greet = py
        .file_symbols("pkg/mod.py")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "greet")
        .unwrap();
    assert!(greet.exported);
    assert_eq!(greet.kind, SymbolKind::Function);
    let refresh = py
        .file_symbols("pkg/mod.py")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "refresh")
        .unwrap();
    assert_eq!(refresh.kind, SymbolKind::Method);
    assert_eq!(refresh.qualified, "Session.refresh");
    assert!(!refresh.signature.contains(':'));

    let (_d, go) = fixture_index("go");
    let helper = go
        .file_symbols("pkg/a.go")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "Helper")
        .unwrap();
    assert!(helper.exported);
    let hidden = go
        .file_symbols("pkg/a.go")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "hidden")
        .unwrap();
    assert!(!hidden.exported);
}

#[test]
fn index_signatures_never_contain_body_and_cap_at_200() {
    let long_name = "a".repeat(180);
    let src = format!("pub fn {long_name}(x: i32, y: i32, z: i32) -> i32 {{\n    x + y + z\n}}\n");
    let (_dir, idx) = index_files(&[("src/lib.rs", &src)]);
    let s = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert!(!s.signature.contains('{'));
    assert!(s.signature.chars().count() <= 200);
    assert!(!s.signature.contains("x + y"));
}

#[test]
fn index_rust_impl_qualified_name() {
    let src = "mod a {\n    pub struct T;\n    impl T {\n        pub fn f() {}\n    }\n}\n";
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let f = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "f")
        .unwrap();
    assert_eq!(f.qualified, "a::T::f");
    assert_eq!(f.kind, SymbolKind::Method);
}
