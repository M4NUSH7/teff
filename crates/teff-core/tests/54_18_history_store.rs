//! What happened to every file in every commit is read into the store, on the events the user names.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use teff_core::history::watch::{Event, WatchState, poll};
use teff_core::history::{self, Start, Want};
use teff_core::index::parse_cache::{EXTRACTOR_VERSION, Extraction};
use teff_core::index::{CodeIndex, Lang, facts};
use teff_store::{Db, StoreKind, StorePaths, now_ms};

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
    git(&root, &["config", "core.autocrlf", "false"]);
    Repo { tmp, root }
}

/// Writes (or, with `None`, removes) the files and commits them; the new commit's id.
fn commit(root: &Path, subject: &str, files: &[(&str, Option<&str>)]) -> String {
    for (path, text) in files {
        match text {
            Some(text) => std::fs::write(root.join(path), text).unwrap(),
            None => std::fs::remove_file(root.join(path)).unwrap(),
        }
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", subject]);
    git(root, &["rev-parse", "HEAD"])
}

fn open(tmp: &Path, name: &str, root: &Path) -> (Arc<CodeIndex>, Arc<Db>) {
    let code = Arc::new(Db::open_as(&StorePaths::at(tmp.join(name)).code_db(), StoreKind::Code).unwrap());
    (Arc::new(CodeIndex::open(code.clone(), root.to_path_buf()).unwrap()), code)
}

impl Repo {
    fn open(&self) -> (Arc<CodeIndex>, Arc<Db>) {
        open(self.tmp.path(), "store", &self.root)
    }
}

/// Steps until nothing more is read.
fn scan_all(index: &CodeIndex) {
    for _ in 0..20 {
        let report = history::scan(index, Want::Step).unwrap();
        if report.done || report.commits == 0 {
            return;
        }
    }
}

fn count(code: &Db, sql: &str) -> i64 {
    let sql = sql.to_string();
    code.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
}

/// One `h_files` row: kind, old path, old blob, new blob, lines added, lines removed.
type FileRow = (String, Option<String>, Option<String>, Option<String>, i64, i64);

fn file_row(code: &Db, sha: &str, path: &str) -> FileRow {
    let (sha, path) = (sha.to_string(), path.to_string());
    code.read(move |c| {
        Ok(c.query_row(
            "SELECT kind, old_path, old_blob, new_blob, added, removed FROM h_files WHERE sha = ?1 AND path = ?2",
            (&sha, &path),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?)
    })
    .unwrap()
}

#[test]
fn every_change_kind_is_recorded() {
    let r = empty_repo();
    let first = commit(&r.root, "add", &[("a.txt", Some("one\ntwo\n")), ("b.txt", Some("gone\n")), ("c.txt", Some("keeps its text\nover a rename\n"))]);
    let edit = commit(&r.root, "edit", &[("a.txt", Some("one\nTWO\nthree\n"))]);
    let delete = commit(&r.root, "delete", &[("b.txt", None)]);
    git(&r.root, &["mv", "c.txt", "d.txt"]);
    let rename = commit(&r.root, "rename", &[]);
    let (index, code) = r.open();
    scan_all(&index);

    let blob = |rev: &str| Some(git(&r.root, &["rev-parse", rev]));
    let row = |kind: &str, old_path: Option<&str>, old: Option<String>, new: Option<String>, added, removed| -> FileRow {
        (kind.to_string(), old_path.map(str::to_string), old, new, added, removed)
    };
    assert_eq!(file_row(&code, &first, "a.txt"), row("added", None, None, blob(&format!("{first}:a.txt")), 2, 0));
    assert_eq!(file_row(&code, &edit, "a.txt"), row("modified", None, blob(&format!("{first}:a.txt")), blob(&format!("{edit}:a.txt")), 2, 1));
    assert_eq!(file_row(&code, &delete, "b.txt"), row("deleted", None, blob(&format!("{first}:b.txt")), None, 0, 1));
    assert_eq!(file_row(&code, &rename, "d.txt"), row("renamed", Some("c.txt"), blob(&format!("{first}:c.txt")), blob(&format!("{rename}:d.txt")), 0, 0));
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 4);
}

#[test]
fn a_commit_is_stored_once() {
    let r = empty_repo();
    let base = commit(&r.root, "base", &[("a.txt", Some("base\n"))]);
    git(&r.root, &["switch", "-q", "-c", "side"]);
    commit(&r.root, "side", &[("s.txt", Some("side\n"))]);
    git(&r.root, &["switch", "-q", "main"]);
    commit(&r.root, "main", &[("m.txt", Some("main\n"))]);
    let (index, code) = r.open();
    scan_all(&index);
    git(&r.root, &["switch", "-q", "side"]);
    scan_all(&index);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 3);
    assert_eq!(count(&code, &format!("SELECT count(*) FROM h_files WHERE sha = '{base}'")), 1);
}

#[test]
fn symbols_added_removed_changed() {
    let r = empty_repo();
    let before = "pub fn same() {}\npub fn keep() {\n    1;\n}\npub fn gone() {}\n";
    let after = "pub fn same() {}\npub fn keep() {\n    2;\n}\npub fn fresh() {}\n";
    let first = commit(&r.root, "before", &[("a.rs", Some(before))]);
    let second = commit(&r.root, "after", &[("a.rs", Some(after))]);
    let (index, code) = r.open();
    for (rev, text) in [(&first, before), (&second, after)] {
        let blob = git(&r.root, &["rev-parse", &format!("{rev}:a.rs")]);
        let bytes = facts::encode(&Extraction::of(text, Lang::Rust));
        code.write(move |tx| {
            tx.execute(
                "INSERT OR REPLACE INTO facts (blob, version, lang, facts, at) VALUES (?1, ?2, 'rust', ?3, ?4)",
                (&blob, EXTRACTOR_VERSION, &bytes, now_ms()),
            )?;
            Ok(())
        })
        .unwrap();
    }
    scan_all(&index);
    let rows: Vec<(String, String)> = code
        .read(move |c| {
            let mut stmt = c.prepare("SELECT qualified, change FROM h_symbols WHERE sha = ?1 AND path = 'a.rs' ORDER BY qualified")?;
            let rows = stmt.query_map([&second], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    let want: Vec<(String, String)> = [("fresh", "added"), ("gone", "removed"), ("keep", "changed")]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
    assert_eq!(rows, want);
}

/// `n` commits of one growing file, written in one `git fast-import`.
fn many_commits(root: &Path, n: usize) {
    let mut stream = String::new();
    for i in 0..n {
        let subject = format!("commit {i:03}");
        let body = format!("{i}\n");
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter t <t@example.invalid> {} +0000\ndata {}\n{subject}\nM 100644 inline f.txt\ndata {}\n{body}\n",
            1_700_000_000 + i * 60,
            subject.len(),
            body.len()
        ));
    }
    let mut child = Command::new("git").arg("-C").arg(root).args(["fast-import", "--quiet"]).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    git(root, &["reset", "-q", "--hard"]);
}

#[test]
fn newest_first_and_only_while_idle() {
    let r = empty_repo();
    many_commits(&r.root, 600);
    let (index, code) = r.open();
    index.gate().set_busy(true);
    assert_eq!(history::scan(&index, Want::Step).unwrap().commits, 0, "a turn is running");
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 0);

    index.gate().set_busy(false);
    let step = history::scan(&index, Want::Step).unwrap();
    assert!(!step.done, "{step:?}");
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 200);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits WHERE subject = 'commit 599'"), 1);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits WHERE subject = 'commit 000'"), 0);

    index.gate().set_busy(true);
    history::scan(&index, Want::Step).unwrap();
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 200, "the pass stops when a turn starts");
}

#[test]
fn events_are_named() {
    let r = empty_repo();
    commit(&r.root, "base", &[("a.txt", Some("base\n"))]);
    git(&r.root, &["switch", "-q", "-c", "side"]);
    commit(&r.root, "side", &[("s.txt", Some("side\n"))]);
    git(&r.root, &["switch", "-q", "main"]);
    let mut state = WatchState::open(&r.root);
    poll(&mut state);

    commit(&r.root, "next", &[("a.txt", Some("next\n"))]);
    assert_eq!(poll(&mut state), vec![Event::Commit]);
    git(&r.root, &["merge", "-q", "--no-ff", "--no-edit", "side"]);
    assert_eq!(poll(&mut state), vec![Event::Merge]);
    git(&r.root, &["switch", "-q", "-c", "other"]);
    assert_eq!(poll(&mut state), vec![Event::Checkout]);
    git(&r.root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(poll(&mut state), vec![Event::Push]);
    assert_eq!(poll(&mut state), Vec::new(), "nothing happened");
}

/// Waits up to `limit` for `done`.
fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    done()
}

#[test]
fn the_on_list_decides() {
    let r = empty_repo();
    commit(&r.root, "base", &[("a.txt", Some("base\n"))]);
    let (index, code) = r.open();
    assert!(history::start(Start { index: index.clone(), on: Vec::new(), after_scan: None }).is_none(), "an empty list starts nothing");

    let scans = Arc::new(AtomicUsize::new(0));
    let seen = scans.clone();
    let after: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    let reader = history::start(Start { index: index.clone(), on: vec!["push".to_string()], after_scan: Some(after) });
    let reader = reader.expect("a list with an event starts the reader");
    // One watch period first, so the reader has its starting point.
    std::thread::sleep(Duration::from_secs(3));
    commit(&r.root, "next", &[("a.txt", Some("next\n"))]);
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 0, "a commit is not on the list");
    git(&r.root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert!(within(Duration::from_secs(20), || scans.load(Ordering::SeqCst) > 0), "a moved remote ref is");
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 2);
    index.request_stop();
    reader.join().unwrap();
}

#[test]
fn a_ref_moved_without_a_folder_time() {
    let r = empty_repo();
    let first = commit(&r.root, "one", &[("a.txt", Some("one\n"))]);
    commit(&r.root, "two", &[("a.txt", Some("two\n"))]);
    let mut state = WatchState::open(&r.root);
    poll(&mut state);
    let loose = r.root.join(".git").join("refs").join("heads").join("main");
    assert!(loose.is_file(), "the ref is a file of its own");
    std::thread::sleep(Duration::from_millis(50));
    // Writing into the file leaves every folder time as it was.
    std::fs::write(&loose, format!("{first}\n")).unwrap();
    assert_eq!(poll(&mut state), vec![Event::Commit]);
}

/// Whether `changes-with` joins two files, in either direction, as an inferred edge.
fn together(code: &Db, a: &str, b: &str) -> bool {
    count(
        code,
        &format!(
            "SELECT count(*) FROM edges WHERE rel = 'changes-with' AND origin = 'inferred'
             AND ((caller = 'f:{a}' AND callee = 'f:{b}') OR (caller = 'f:{b}' AND callee = 'f:{a}'))"
        ),
    ) > 0
}

#[test]
fn changes_with() {
    let r = empty_repo();
    let mut n = 0;
    let mut change = |paths: &[String]| {
        n += 1;
        let text = format!("{n}\n");
        let files: Vec<(&str, Option<&str>)> = paths.iter().map(|p| (p.as_str(), Some(text.as_str()))).collect();
        commit(&r.root, &format!("change {n}"), &files);
    };
    let paths = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for _ in 0..3 {
        change(&paths(&["a.txt", "b.txt"]));
    }
    for _ in 0..5 {
        change(&paths(&["b.txt"]));
    }
    for _ in 0..2 {
        change(&paths(&["c.txt", "d.txt"]));
    }
    for _ in 0..3 {
        change(&paths(&["e.txt", "f.txt"]));
    }
    for _ in 0..8 {
        change(&paths(&["e.txt"]));
        change(&paths(&["f.txt"]));
    }
    let large: Vec<String> = ["g.txt".to_string(), "h.txt".to_string()].into_iter().chain((0..58).map(|i| format!("bulk{i}.txt"))).collect();
    for _ in 0..3 {
        change(&large);
    }
    let (index, code) = r.open();
    scan_all(&index);
    assert!(together(&code, "a.txt", "b.txt"), "three times, every time the rarer one changed");
    assert!(!together(&code, "c.txt", "d.txt"), "twice is too few");
    assert!(!together(&code, "e.txt", "f.txt"), "three of eleven is under 30%");
    assert!(!together(&code, "g.txt", "h.txt"), "a commit of 60 files is not counted");
}

#[test]
fn history_of_the_view_only() {
    let r = empty_repo();
    let base = commit(&r.root, "base", &[("a.txt", Some("base\n"))]);
    git(&r.root, &["switch", "-q", "-c", "side"]);
    let side = commit(&r.root, "side", &[("s.txt", Some("side\n"))]);
    let (index, _) = r.open();
    scan_all(&index);
    assert_eq!(history::commits(&index).unwrap(), vec![side.clone(), base.clone()]);
    git(&r.root, &["switch", "-q", "main"]);
    let main = commit(&r.root, "main", &[("m.txt", Some("main\n"))]);
    scan_all(&index);
    assert_eq!(history::commits(&index).unwrap(), vec![main, base]);
}

#[test]
fn shallow_empty_and_no_git() {
    let full = empty_repo();
    commit(&full.root, "one", &[("a.txt", Some("one\n"))]);
    commit(&full.root, "two", &[("a.txt", Some("two\n"))]);
    let (index, code) = full.open();
    scan_all(&index);
    assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 2, "a whole repository has its history");

    let shallow = full.tmp.path().join("shallow");
    let url = format!("file:///{}", full.root.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    git(full.tmp.path(), &["clone", "-q", "--depth", "1", &url, shallow.to_str().unwrap()]);
    let empty = empty_repo();
    let plain = full.tmp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    for (name, root) in [("s", shallow.as_path()), ("e", empty.root.as_path()), ("p", plain.as_path())] {
        let (index, code) = open(full.tmp.path(), name, root);
        scan_all(&index);
        assert_eq!(count(&code, "SELECT count(*) FROM h_commits"), 0, "{name}");
        assert_eq!(history::commits(&index).unwrap(), Vec::<String>::new(), "{name}");
    }
}
