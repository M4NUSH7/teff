//! [SOT:index:guard] Which roots are indexed, and that quitting never waits for a build.

use crate::commands_common;
use crate::loop_common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use loop_common::{Env, next_event};
use teff_core::index::{CodeIndex, Verdict, check_root, open_code};
use teff_core::protocol::Event;
use teff_core::session::{Approvals, open_index};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_store::{ProjectRef, StorePaths};

const CAP: u64 = 20_000;

fn files(dir: &Path, n: usize) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for i in 0..n {
        std::fs::write(
            dir.join("src").join(format!("m{i}.rs")),
            format!("pub fn f{i}() {{}}\n"),
        )
        .unwrap();
    }
}

fn skipped(v: &Verdict, state: &str, reason: &str) {
    match v {
        Verdict::Skip { state: s, reason: r, note } => {
            assert_eq!(*s, state, "{v:?}");
            assert!(r.contains(reason), "{v:?}");
            assert!(note.contains(reason), "the note says why: {note}");
            assert!(!note.contains('\n'), "one line: {note}");
        }
        Verdict::Index => panic!("expected a skip ({reason}), got Index"),
    }
}

fn project(root: &Path, is_git: bool) -> ProjectRef {
    ProjectRef {
        id: "00000000".into(),
        name: "p".into(),
        root: root.to_path_buf(),
        is_git,
    }
}

#[test]
fn guard_home_folder_is_not_indexed() {
    let dir = tempfile::tempdir().unwrap();
    files(dir.path(), 3);
    let v = check_root(dir.path(), false, true, CAP, Some(dir.path()));
    skipped(&v, "skipped", "home folder");
    // Even with git above it, the home folder is never indexed.
    let v = check_root(dir.path(), true, true, CAP, Some(dir.path()));
    skipped(&v, "skipped", "home folder");
    // A different home leaves the project alone.
    let other = tempfile::tempdir().unwrap();
    assert_eq!(
        check_root(dir.path(), false, true, CAP, Some(other.path())),
        Verdict::Index
    );
}

#[test]
fn guard_drive_root_is_not_indexed() {
    let cwd = std::env::current_dir().unwrap();
    let root = cwd.ancestors().last().unwrap().to_path_buf();
    let v = check_root(&root, false, true, CAP, None);
    skipped(&v, "skipped", "drive root");
    let v = check_root(&root, true, true, CAP, None);
    skipped(&v, "skipped", "drive root");
}

#[test]
fn guard_big_folder_without_git_is_not_indexed_but_a_repo_is() {
    let dir = tempfile::tempdir().unwrap();
    files(dir.path(), 12);
    skipped(&check_root(dir.path(), false, true, 5, None), "skipped", "no git");
    // Exactly at the cap is fine; one over is not.
    assert_eq!(check_root(dir.path(), false, true, 12, None), Verdict::Index);
    skipped(&check_root(dir.path(), false, true, 11, None), "skipped", "no git");
    // 0 means no limit.
    assert_eq!(check_root(dir.path(), false, true, 0, None), Verdict::Index);
    // A git repo above the cap is still indexed.
    assert_eq!(check_root(dir.path(), true, true, 5, None), Verdict::Index);
}

#[test]
fn guard_count_stops_at_the_cap() {
    // 3000 files, cap 10: the verdict does not depend on counting them all.
    let dir = tempfile::tempdir().unwrap();
    files(dir.path(), 3000);
    let t = std::time::Instant::now();
    skipped(&check_root(dir.path(), false, true, 10, None), "skipped", "no git");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn guard_disabled_index_is_off() {
    let dir = tempfile::tempdir().unwrap();
    files(dir.path(), 2);
    let v = check_root(dir.path(), true, false, CAP, None);
    skipped(&v, "off", "index.enabled");
}

#[test]
fn guard_open_index_opens_nothing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    files(dir.path(), 12);
    let db = open_code(&StorePaths::at(dir.path())).unwrap().db;
    let p = project(dir.path(), false);

    let (index, note) = open_index(&db, &p, true, 5, None);
    assert!(index.is_none());
    let note = note.expect("a note");
    assert!(note.starts_with("Not indexing "), "{note}");
    assert!(note.contains("no git"), "{note}");
    db.flush().unwrap();
    assert!(teff_core::index::status_line(&db).starts_with("index: skipped"));

    let (index, note) = open_index(&db, &p, true, 5, Some(dir.path()));
    assert!(index.is_none());
    assert!(note.unwrap().contains("home folder"));
    db.flush().unwrap();
    assert!(teff_core::index::status_line(&db).contains("home folder"));

    let (index, note) = open_index(&db, &p, false, CAP, None);
    assert!(index.is_none());
    assert!(note.unwrap().contains("index.enabled"));
    db.flush().unwrap();
    assert!(teff_core::index::status_line(&db).starts_with("index: off"));

    // A git repo above the cap is still indexed, and no note is made.
    let (index, note) = open_index(&db, &project(dir.path(), true), true, 5, None);
    assert!(index.is_some());
    assert!(note.is_none());
    // No row was read or written by the refusals.
    let n: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM index_files", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn guard_session_sends_one_status_note_and_builds_nothing() {
    let env = Env::new();
    files(&env.root, 4);
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[index]\nenabled = false\n").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    let mut note = None;
    loop {
        match next_event(&mut front).await {
            Event::StatusNote { key, text } if key == "index" => note = Some(text),
            Event::SessionStarted { .. } => break,
            _ => {}
        }
    }
    let note = note.expect("the index note arrives with the session start");
    assert!(note.contains("index.enabled"), "{note}");
    loop_common::finish(front, handle).await;
    let db = env.code_db();
    let n: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM index_files", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 0, "nothing was indexed");
    assert!(teff_core::index::status_line(&db).starts_with("index: off"));
}

fn many(dir: &Path, n: usize) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    for i in 0..n {
        let body = format!(
            "pub struct S{i};\nimpl S{i} {{\n    pub fn run(&self) -> usize {{ helper_{i}() }}\n}}\nfn helper_{i}() -> usize {{ {i} }}\n"
        );
        std::fs::write(dir.join("src").join(format!("m{i}.rs")), body).unwrap();
    }
}

fn open_at(dir: &Path) -> CodeIndex {
    let db = open_code(&StorePaths::at(dir)).unwrap().db;
    CodeIndex::open(db, dir.to_path_buf()).unwrap()
}

fn indexed(idx: &CodeIndex) -> usize {
    idx.dump()
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("F\t"))
        .count()
}

#[test]
fn quit_a_stopped_build_reads_no_further_file_and_the_next_run_continues() {
    let dir = tempfile::tempdir().unwrap();
    many(dir.path(), 600);
    let idx = open_at(dir.path());

    // The signal is set before the build starts: it ends at the first file boundary.
    idx.request_stop();
    idx.ensure().unwrap();
    assert_eq!(indexed(&idx), 0, "no file was read after the stop signal");
    assert!(idx.stop_requested());

    // The next launch continues from the stored state and ends up equal to a full read.
    idx.clear_stop();
    idx.ensure().unwrap();
    assert_eq!(indexed(&idx), 600);
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}

#[test]
fn quit_stops_a_running_build_at_a_file_boundary_and_commits_what_it_has() {
    let dir = tempfile::tempdir().unwrap();
    many(dir.path(), 2500);
    let idx = Arc::new(open_at(dir.path()));
    let worker = {
        let idx = idx.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            idx.ensure().unwrap();
            t.elapsed()
        })
    };
    // Stop as soon as the first batch is committed.
    let watcher = open_at(dir.path());
    let started = std::time::Instant::now();
    loop {
        let n = watcher.indexed_files().unwrap();
        if n > 0 || started.elapsed() > Duration::from_secs(120) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    idx.request_stop();
    let _took = worker.join().unwrap();
    let kept = watcher.indexed_files().unwrap();
    assert!(kept > 0, "the finished files were committed");
    assert!(kept < 2500, "the build stopped before the end ({kept} of 2500)");
    assert!(
        teff_core::index::status_line(&open_code(&StorePaths::at(dir.path())).unwrap().db)
            .starts_with("index: partial"),
    );

    // Continue: the rest is read, and the result equals a full read.
    idx.clear_stop();
    idx.ensure().unwrap();
    assert_eq!(watcher.indexed_files().unwrap(), 2500);
    assert_eq!(idx.dump().unwrap(), idx.reference_dump().unwrap());
}

fn index_line(events: &[Event]) -> Option<String> {
    events.iter().find_map(|e| match e {
        Event::StatusNote { key, text } if key == "index" => Some(text.clone()),
        _ => None,
    })
}

#[tokio::test]
async fn context_shows_one_index_line_when_indexing_is_off() {
    let env = commands_common::Env::new();
    files(&env.root, 3);
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[index]\nenabled = false\n").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    commands_common::start(&mut front).await;
    let events = commands_common::command(&mut front, "context", "").await;
    let line = index_line(&events).expect("/context sends the index line");
    assert_eq!(line, "index: off (index.enabled is false)");
    front.ops.send(teff_core::protocol::Op::Shutdown).await.unwrap();
    handle.wait().await.unwrap();
}

#[tokio::test]
async fn context_shows_the_index_ready_with_files_and_symbols() {
    let env = commands_common::Env::new();
    files(&env.root, 5);
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    commands_common::start(&mut front).await;
    let mut line = String::new();
    for _ in 0..200 {
        let events = commands_common::command(&mut front, "context", "").await;
        line = index_line(&events).expect("/context sends the index line");
        if line.starts_with("index: ready") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(line.starts_with("index: ready, 5 files, 5 symbols, built "), "{line}");
    front.ops.send(teff_core::protocol::Op::Shutdown).await.unwrap();
    handle.wait().await.unwrap();
}

#[tokio::test]
async fn guard_big_folder_without_git_is_refused_in_the_background_with_one_note() {
    let env = Env::new();
    files(&env.root, 12);
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[index]\nmax_files = 5\n").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    let mut note = None;
    while note.is_none() {
        match next_event(&mut front).await {
            Event::StatusNote { key, text } if key == "index" => note = Some(text),
            _ => {}
        }
    }
    let note = note.unwrap();
    assert!(note.starts_with("Not indexing ") && note.contains("no git"), "{note}");
    loop_common::finish(front, handle).await;
    let db = env.code_db();
    let n: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM index_files", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 0, "nothing was indexed");
    assert!(teff_core::index::status_line(&db).starts_with("index: skipped"));
}
