//! A whole view is parsed on several threads and holds the rows a one-by-one build would write.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use teff_core::index::{CodeIndex, view};
use teff_store::{Db, StoreKind, StorePaths};

const FILES: usize = 300;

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

#[test]
fn a_first_view_is_parsed_on_several_threads_and_equals_a_one_by_one_build() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    for i in 0..FILES {
        let next = (i + 1) % FILES;
        let text = format!("pub fn f{i}() {{\n    crate::m{next}::f{next}();\n}}\n");
        std::fs::write(root.join(format!("m{i}.rs")), text).unwrap();
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.path().join("store")).code_db(), StoreKind::Code).unwrap());
    let index = CodeIndex::open(code.clone(), root.clone()).unwrap();

    let counts = view::reconcile(&index).unwrap();

    assert_eq!(counts.parsed, FILES, "every file is parsed once");
    assert_eq!(index.dump().unwrap(), index.reference_dump().unwrap());
    let threads: Option<String> = code
        .read(|c| {
            let mut stmt = c.prepare("SELECT value FROM index_meta WHERE key = 'parse_threads'")?;
            let mut rows = stmt.query([])?;
            Ok(rows.next()?.map(|r| r.get(0)).transpose()?)
        })
        .unwrap();
    let expected = std::thread::available_parallelism().map_or(1, std::num::NonZero::get).min(8);
    assert_eq!(threads, Some(expected.to_string()), "the threads the last parse ran on");
}
