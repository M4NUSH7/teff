//! A stop request ends the background history reader at once, also in the pause between two looks.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teff_core::history;
use teff_core::index::CodeIndex;
use teff_store::{Db, StoreKind, StorePaths};

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn a_stop_request_ends_the_pause_of_the_history_reader() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.rs"), "pub fn one() {}\n").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "first"]);
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.path().join("store")).code_db(), StoreKind::Code).unwrap());
    let index = Arc::new(CodeIndex::open(code, root).unwrap());

    let reader = history::start(history::Start { index: index.clone(), on: vec!["push".into()], after_scan: None })
        .expect("a reader starts when an event is named");
    std::thread::sleep(Duration::from_millis(500));
    let asked = Instant::now();
    index.request_stop();
    reader.join().unwrap();
    let took = asked.elapsed();
    assert!(took < Duration::from_millis(500), "the reader ended {took:?} after the stop request");
}
