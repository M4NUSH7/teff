use std::sync::Arc;

use teff_core::index::{CodeIndex, SymbolKind};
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

fn id_named(idx: &CodeIndex, file: &str, name: &str) -> teff_core::index::SymbolId {
    idx.file_symbols(file)
        .unwrap()
        .into_iter()
        .find(|s| s.name == name)
        .unwrap()
        .id
}

#[test]
fn index_same_file_call_draws_an_edge() {
    let src = "function inner() {}\nfunction outer() {\n    inner();\n}\n";
    let (_dir, idx) = index_files(&[("src/a.ts", src)]);
    let inner = id_named(&idx, "src/a.ts", "inner");
    let outer = id_named(&idx, "src/a.ts", "outer");
    let callers = idx.callers(&inner).unwrap();
    assert_eq!(callers.len(), 1);
    assert_eq!(callers[0].id, outer);
}

#[test]
fn index_import_call_draws_an_edge() {
    let (_dir, idx) = index_files(&[
        ("src/auth.ts", "export function login() {\n  return 1;\n}\n"),
        (
            "src/refresh.ts",
            "import { login } from \"./auth\";\nexport function rotate() {\n  return login();\n}\n",
        ),
    ]);
    let login = id_named(&idx, "src/auth.ts", "login");
    let rotate = id_named(&idx, "src/refresh.ts", "rotate");
    let callers = idx.callers(&login).unwrap();
    assert!(callers.iter().any(|s| s.id == rotate), "{callers:?}");
}

#[test]
fn index_unique_exported_call_draws_an_edge() {
    let (_dir, idx) = index_files(&[
        ("src/a.ts", "export function helper() {}\n"),
        ("src/b.ts", "export function run() {\n  helper();\n}\n"),
    ]);
    let helper = id_named(&idx, "src/a.ts", "helper");
    let run = id_named(&idx, "src/b.ts", "run");
    let callers = idx.callers(&helper).unwrap();
    assert_eq!(callers.len(), 1);
    assert_eq!(callers[0].id, run);
}

#[test]
fn index_ambiguous_name_draws_no_edge() {
    let (_dir, idx) = index_files(&[
        ("src/a.ts", "export function helper() {}\n"),
        ("src/c.ts", "export function helper() {}\n"),
        ("src/b.ts", "export function run() {\n  helper();\n}\n"),
    ]);
    let a = id_named(&idx, "src/a.ts", "helper");
    let c = id_named(&idx, "src/c.ts", "helper");
    assert!(idx.callers(&a).unwrap().is_empty());
    assert!(idx.callers(&c).unwrap().is_empty());
}

#[test]
fn index_scoped_call_draws_edge_to_type() {
    let src = concat!(
        "pub struct Db;\n",
        "impl Db {\n",
        "    pub fn open() -> Db { Db }\n",
        "}\n",
        "pub fn use_db() {\n",
        "    let _ = Db::open();\n",
        "}\n",
    );
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let db = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "Db")
        .unwrap();
    assert_eq!(db.kind, SymbolKind::Struct);
    let use_db = id_named(&idx, "src/lib.rs", "use_db");
    let callers = idx.callers(&db.id).unwrap();
    assert!(
        callers.iter().any(|s| s.id == use_db),
        "Db::open should edge to struct Db; callers={callers:?}"
    );
    let open = id_named(&idx, "src/lib.rs", "open");
    let open_callers = idx.callers(&open).unwrap();
    assert!(
        open_callers.iter().any(|s| s.id == use_db),
        "Db::open should still edge to the method; callers={open_callers:?}"
    );
}

#[test]
fn index_constructor_call_draws_edge_to_type() {
    let src = concat!(
        "pub struct Color(u8);\n",
        "pub fn paint() {\n",
        "    let _ = Color(1);\n",
        "}\n",
    );
    let (_dir, idx) = index_files(&[("src/lib.rs", src)]);
    let color = idx
        .file_symbols("src/lib.rs")
        .unwrap()
        .into_iter()
        .find(|s| s.name == "Color")
        .unwrap();
    assert_eq!(color.kind, SymbolKind::Struct);
    let paint = id_named(&idx, "src/lib.rs", "paint");
    let callers = idx.callers(&color.id).unwrap();
    assert!(
        callers.iter().any(|s| s.id == paint),
        "Color(1) should edge to struct Color; callers={callers:?}"
    );
}
