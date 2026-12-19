//! History reads every new commit, follows its own checkout, and keeps what it could not finish open.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use teff_core::config::ReasonsConfig;
use teff_core::history::watch::{Event, WatchState, poll};
use teff_core::history::{self, Want, reasons};
use teff_core::index::CodeIndex;
use teff_core::memory::stale;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Decoded};
use teff_store::{Db, StoreKind, StorePaths};

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Repo {
    tmp: tempfile::TempDir,
    root: PathBuf,
}

fn empty_repo() -> Repo {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    for (key, value) in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git(&root, &["config", key, value]);
    }
    Repo { tmp, root }
}

fn commit(root: &Path, subject: &str, files: &[(String, String)]) -> String {
    for (path, text) in files {
        std::fs::write(root.join(path), text).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", subject]);
    git(root, &["rev-parse", "HEAD"])
}

fn one(path: &str, text: &str) -> Vec<(String, String)> {
    vec![(path.to_string(), text.to_string())]
}

/// `count` commits on top of `main`, numbered from `from`, written in one `git fast-import`.
fn many_commits(root: &Path, from: usize, count: usize) {
    let mut stream = String::new();
    for i in from..from + count {
        let subject = format!("commit {i:04}");
        let body = format!("{i}\n");
        let parent = if i == from && from > 0 { "from refs/heads/main^0\n" } else { "" };
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter t <t@example.invalid> {} +0000\ndata {}\n{subject}\n{parent}M 100644 inline f.txt\ndata {}\n{body}\n",
            1_700_000_000 + i * 60,
            subject.len(),
            body.len()
        ));
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    git(root, &["reset", "-q", "--hard"]);
}

fn open(repo: &Repo) -> (CodeIndex, Arc<Db>) {
    let paths = StorePaths::at(repo.tmp.path().join("store"));
    let code = Arc::new(Db::open_as(&paths.code_db(), StoreKind::Code).unwrap());
    (CodeIndex::open(code.clone(), repo.root.clone()).unwrap(), code)
}

fn scan_all(index: &CodeIndex) {
    for _ in 0..50 {
        let report = history::scan(index, Want::Step).unwrap();
        if report.done || report.commits == 0 {
            return;
        }
    }
}

fn count(db: &Db, sql: &str) -> i64 {
    let sql = sql.to_string();
    db.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
}

#[test]
fn every_commit_past_the_watermark_is_stored() {
    let r = empty_repo();
    many_commits(&r.root, 0, 3);
    let (index, code) = open(&r);
    scan_all(&index);
    many_commits(&r.root, 3, 450);
    scan_all(&index);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 453);
}

#[test]
fn a_commit_made_while_a_range_is_paged_is_stored() {
    let r = empty_repo();
    many_commits(&r.root, 0, 3);
    let (index, code) = open(&r);
    scan_all(&index);
    many_commits(&r.root, 3, 450);
    history::scan(&index, Want::Step).unwrap();
    many_commits(&r.root, 453, 2);
    scan_all(&index);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 455);
}

#[test]
fn a_linked_worktree_sees_its_own_head() {
    let r = empty_repo();
    commit(&r.root, "base", &one("a.txt", "base\n"));
    let linked = r.tmp.path().join("linked");
    git(&r.root, &["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap()]);
    let mut state = WatchState::open(&linked);
    poll(&mut state);
    commit(&linked, "in the worktree", &one("b.txt", "side\n"));
    assert_eq!(poll(&mut state), vec![Event::Commit]);
    commit(&r.root, "in the main checkout", &one("a.txt", "main\n"));
    assert_eq!(poll(&mut state), Vec::new());
}

#[test]
fn a_side_without_facts_gives_no_symbol_rows() {
    let r = empty_repo();
    let files = |body: u32| -> Vec<(String, String)> {
        (0..100)
            .map(|i| (format!("f{i:03}.rs"), format!("pub fn f{i:03}() {{\n    {body};\n}}\n")))
            .collect()
    };
    commit(&r.root, "before", &files(1));
    // One added file makes the 200-blob budget run out between the two sides of the last file.
    let mut after = files(2);
    after.push(("a.rs".to_string(), "pub fn a() {}\n".to_string()));
    let second = commit(&r.root, "after", &after);
    let (index, code) = open(&r);
    scan_all(&index);
    let of_second = format!("SELECT count(*) FROM h_symbols WHERE sha = '{second}' AND path LIKE 'f%'");
    assert_eq!(count(&code, &format!("{of_second} AND change <> 'changed'")), 0);
    assert!(count(&code, &format!("{of_second} AND change = 'changed'")) > 0);
}

#[test]
fn a_failed_call_leaves_the_commit_open() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = StorePaths::at(tmp.path().join("state"));
    let memory = Db::open(&paths.memory_db()).unwrap();
    let code = Db::open_as(&paths.code_db(), StoreKind::Code).unwrap();
    memory
        .write(|tx| {
            Ok(tx.execute_batch(
                "INSERT OR REPLACE INTO reason_state (key, value) VALUES ('since', '0');
                 INSERT INTO memories (id, content, type, created_at, updated_at, symbols, sources)
                 VALUES ('0191abcdef0123456789000000000001', 'uploads retry', 'fact', 1, 1, '[\"upload_retry\"]', '[]')",
            )?)
        })
        .unwrap();
    code.write(|tx| {
        Ok(tx.execute_batch(
            "INSERT INTO h_commits (sha, at, subject, files) VALUES ('abababababababababababababababababababab', 5, 'retry the upload', 1);
             INSERT INTO h_symbols (sha, path, qualified, kind, change)
             VALUES ('abababababababababababababababababababab', 'src/upload.rs', 'upload_retry', 'function', 'changed')",
        )?)
    })
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let failing = Asker::scripted(Arc::new(move |_, _, questions| {
        seen.fetch_add(1, Ordering::SeqCst);
        let unknown = Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: String::new(), cached: false };
        questions.iter().map(|_| unknown.clone()).collect()
    }));
    let cfg = ReasonsConfig::default();
    for _ in 0..2 {
        reasons::pass(&memory, &code, Some(&failing), &cfg, 0.9).unwrap();
    }
    assert_eq!(count(&memory, "SELECT count(*) FROM reasons"), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 2, "asked again on the next pass");
}

#[test]
fn a_list_cached_mid_scan_is_not_served_later() {
    let r = empty_repo();
    many_commits(&r.root, 0, 450);
    let (index, _) = open(&r);
    history::scan(&index, Want::Step).unwrap();
    assert_eq!(history::commits(&index).unwrap().len(), 200);
    scan_all(&index);
    assert_eq!(history::commits(&index).unwrap().len(), 450);
}

#[test]
fn an_unindexed_symbol_does_not_make_its_memory_stale() {
    let r = empty_repo();
    std::fs::write(r.root.join("auth.rs"), "pub fn login() -> bool {\n    true\n}\n").unwrap();
    let (index, code) = open(&r);
    index.ensure().unwrap();
    let id = index.find("login", 1).unwrap()[0].id.0.clone();
    let paths = StorePaths::at(r.tmp.path().join("state"));
    let memory = Db::open(&paths.memory_db()).unwrap();
    let not_yet = Db::open_as(&paths.code_db(), StoreKind::Code).unwrap();
    memory
        .write(|tx| {
            Ok(tx.execute_batch(
                "INSERT INTO memories (id, content, type, created_at, updated_at, symbols, sources)
                 VALUES ('0191abcdef0123456789000000000001', 'login checks', 'fact', 1, 1, '[]', '[]')",
            )?)
        })
        .unwrap();
    stale::pin(&memory, &not_yet, &r.root, "0191abcdef0123456789000000000001", std::slice::from_ref(&id));
    assert_eq!(stale::check(&memory, &code, &r.root), 0);
    assert_eq!(count(&memory, "SELECT count(*) FROM memories WHERE stale_since IS NOT NULL"), 0);
    assert_eq!(count(&memory, "SELECT count(*) FROM links WHERE rel = 'cites'"), 1, "still cited");
}
