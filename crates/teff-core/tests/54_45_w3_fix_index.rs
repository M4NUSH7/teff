//! A real index stores the typed relations; a view rebuild ranks symbols and writes comparable file rows.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use teff_core::index::{CodeIndex, view};
use teff_store::{Db, StoreKind, StorePaths};

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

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

struct Repo {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    code: Arc<Db>,
    index: CodeIndex,
}

fn repo(files: &[(&str, &str)], is_git: bool) -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    for (path, text) in files {
        write(&root, path, text);
    }
    if is_git {
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "core.autocrlf", "false"]);
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "first"]);
    }
    let store = tmp.path().join("store");
    let code = Arc::new(Db::open_as(&StorePaths::at(&store).code_db(), StoreKind::Code).unwrap());
    let index = CodeIndex::open(code.clone(), root.clone()).unwrap();
    Repo { _tmp: tmp, root, code, index }
}

impl Repo {
    fn count(&self, sql: &str) -> i64 {
        let sql = sql.to_string();
        self.code.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
    }

    fn rel(&self, rel: &str) -> i64 {
        self.count(&format!("SELECT count(*) FROM edges WHERE rel = '{rel}'"))
    }
}

const LIB: &str = "mod header;\nuse crate::header::parse_header;\n\n#[test]\nfn test_parse_header() {\n    parse_header();\n}\n";
const HEADER: &str = "pub fn parse_header() {}\n";

#[test]
fn a_real_index_stores_tests_and_imports_edges() {
    let r = repo(&[("src/lib.rs", LIB), ("src/header.rs", HEADER)], false);
    r.index.ensure().unwrap();
    assert!(r.rel("tests") > 0, "no tests edge");
    assert!(r.rel("imports") > 0, "no imports edge");
}

#[test]
fn a_view_rebuild_computes_ranks() {
    let r = repo(&[("src/lib.rs", LIB), ("src/header.rs", HEADER)], true);
    view::reconcile(&r.index).unwrap();
    let found = r.index.find("parse_header", 20).unwrap();
    assert!(found.iter().any(|s| s.rank > 0.0), "{found:?}");
    assert!(r.rel("tests") > 0, "no tests edge after a view rebuild");
}

#[test]
fn a_view_rebuild_writes_file_rows_a_touch_finds_unchanged() {
    let r = repo(&[("src/lib.rs", LIB), ("src/header.rs", HEADER)], true);
    view::reconcile(&r.index).unwrap();
    let lines = r.count("SELECT lines FROM index_files WHERE path = 'src/header.rs'");
    assert!(lines > 0, "lines = {lines}");
    assert!(!r.index.touch("src/header.rs").unwrap(), "an unchanged file was reported changed");
}

#[test]
fn typed_edges_survive_an_incremental_update() {
    let r = repo(
        &[
            ("src/lib.rs", "mod shape;\nmod square;\nmod draw;\n"),
            ("src/shape.rs", "pub trait Shape {}\n"),
            ("src/square.rs", "pub struct Square;\n"),
            ("src/draw.rs", "use crate::shape::Shape;\nuse crate::square::Square;\n\nimpl Shape for Square {}\n\npub fn draw(s: Square) {}\n"),
        ],
        false,
    );
    r.index.ensure().unwrap();
    assert_eq!(r.rel("implements"), 1);
    assert!(r.rel("uses-type") > 0);

    write(&r.root, "src/square.rs", "pub struct Square;\n\npub fn unit() -> Square {\n    Square\n}\n");
    r.index.ensure().unwrap();
    assert_eq!(r.rel("implements"), 1);
    assert_eq!(r.index.dump().unwrap(), r.index.reference_dump().unwrap());

    std::fs::remove_file(r.root.join("src/draw.rs")).unwrap();
    r.index.ensure().unwrap();
    assert_eq!(r.rel("implements"), 0);
    assert_eq!(r.index.dump().unwrap(), r.index.reference_dump().unwrap());
}
