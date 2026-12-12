//! Index on first touch: `index.when`, one file indexed on demand, the rest filled in while the engine is idle.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use teff_core::code_tool::{CodeTools, Outline};
use teff_core::index::CodeIndex;
use teff_core::protocol::{FrontEnd, Op};
use teff_core::session::{Approvals, BuilderFn, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_core::tool::{Tool, ToolProvider};
use teff_store::{Db, TeffHome};
use tools_common::*;

const FILES: [&str; 4] = ["src/a.rs", "src/b.rs", "src/c.rs", "src/d.rs"];

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn four_files(root: &Path) {
    for (i, rel) in FILES.iter().enumerate() {
        write(root, rel, &format!("pub fn function_{i}() {{}}\n"));
    }
}

fn count(index: &CodeIndex) -> usize {
    index.indexed_files().unwrap_or(0)
}

/// Waits up to ten seconds for `ready`.
async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}");
}

/// A session over a project of four small files with `index.when` set, and its index.
struct Open {
    index: Arc<CodeIndex>,
    front: FrontEnd,
    handle: SessionHandle,
    _temp: tempfile::TempDir,
}

fn open_session(when: &str) -> Open {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    four_files(&root);
    let home = TeffHome::at(temp.path().join("home"));
    home.ensure().unwrap();
    std::fs::write(home.config_toml(), "[judge]\nmode = 'auto'\nconsent.google = false\nconsent.jev = false\n").unwrap();
    let mut prepared = prepare_in(home, &root).unwrap();
    prepared.settings.config.index.when = when.to_string();
    let script = Arc::new(ScriptedProvider::new(vec![text_reply("PASS")]));
    let slot: Arc<Mutex<Option<Arc<CodeIndex>>>> = Arc::new(Mutex::new(None));
    let taken = slot.clone();
    let builder: BuilderFn = Box::new(move |b| {
        *taken.lock().unwrap() = b.index().cloned();
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(teff_core::engine::DirectPipeline));
    });
    let options = SessionOptions { approvals: Approvals::DenyAll, builder: Some(builder), ..Default::default() };
    let (front, handle) = open(prepared, options).unwrap();
    let index = slot.lock().unwrap().clone().expect("the session opened an index");
    Open { index, front, handle, _temp: temp }
}

impl Open {
    /// Ends the session and waits for the engine and the fill to stop.
    async fn close(self) {
        let _ = self.front.ops.send(Op::Shutdown).await;
        tokio::time::timeout(Duration::from_secs(10), self.handle.wait()).await.expect("the session ended in time").unwrap();
    }
}

/// An index over `root` that nothing has built, with its own database.
fn bare_index(root: &Path) -> (CodeIndex, tempfile::TempDir) {
    let store = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&store.path().join("teff.db")).unwrap());
    (CodeIndex::open(db, root.to_path_buf()).unwrap(), store)
}

#[tokio::test]
async fn start_builds_at_open() {
    let s = open_session("start");
    until("the index was not complete after open", || count(&s.index) == FILES.len()).await;
    s.close().await;
}

#[tokio::test]
async fn touch_builds_nothing_at_open() {
    let s = open_session("touch");
    for _ in 0..20 {
        if count(&s.index) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(count(&s.index), 0, "no file is indexed at open");
    assert!(!s.index.is_indexed("src/a.rs").unwrap());
    s.close().await;
}

#[test]
fn touch_indexes_one_file() {
    let dir = tempfile::tempdir().unwrap();
    four_files(dir.path());
    let (index, _store) = bare_index(dir.path());
    assert!(index.touch("src/a.rs").unwrap(), "the first touch indexes the file");
    assert_eq!(count(&index), 1, "that file only");
    assert!(index.is_indexed("src/a.rs").unwrap());
    assert!(!index.is_indexed("src/b.rs").unwrap());
    assert!(!index.touch("src/a.rs").unwrap(), "a current file is not indexed again");
    assert_eq!(count(&index), 1);
}

#[test]
fn touch_skips_excluded_and_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "src/ok.rs", "pub fn ok() {}\n");
    write(dir.path(), ".scratch/x.rs", "pub fn scratch() {}\n");
    write(dir.path(), "notes.txt", "plain words\n");
    let (index, _store) = bare_index(dir.path());
    assert!(index.touch("src/ok.rs").unwrap());
    assert!(!index.touch(".scratch/x.rs").unwrap(), "an excluded path is not indexed");
    assert!(!index.touch("notes.txt").unwrap(), "a file of no supported language is not indexed");
    assert_eq!(count(&index), 1);
    assert!(!index.is_indexed(".scratch/x.rs").unwrap());
}

#[tokio::test]
async fn read_touches_before_shaping() {
    let env = Env::new();
    let mut big = String::from("pub fn tiny() {}\n\npub fn long_one() {\n");
    for _ in 0..250 {
        big.push_str("    let _x = 1;\n");
    }
    big.push_str("}\n");
    env.write("src/big.rs", &big);
    // No build: the index has not seen the file.
    let index = Arc::new(CodeIndex::open(env.db.clone(), env.root.clone()).unwrap());
    assert_eq!(count(&index), 0);
    let provider = env.provider(env.no_rtk(), &[]);
    provider.read_shaper(Arc::new(Outline));
    let read = tool(&provider.tools(&session_agent()), "read");
    let mut cx = env.cx("c1");
    cx.index = Some(index.clone());
    let out = run(&read, json!({"path": "src/big.rs"}), &cx).await;
    assert!(out.content.starts_with("[outline of src/big.rs, 254 lines"), "{}", out.content);
    assert!(index.is_indexed("src/big.rs").unwrap(), "the read indexed the file it shaped");
}

#[tokio::test]
async fn first_touch_starts_the_fill() {
    let s = open_session("touch");
    assert!(s.index.touch("src/a.rs").unwrap(), "the first touch indexes its file");
    until("the other files were not filled in", || count(&s.index) == FILES.len()).await;
    s.close().await;
}

#[tokio::test]
async fn fill_waits_while_busy() {
    let s = open_session("touch");
    s.index.gate().set_busy(true);
    assert!(s.index.touch("src/a.rs").unwrap());
    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(count(&s.index), 1, "the fill waits while a turn runs");
    }
    s.index.gate().set_busy(false);
    until("the fill did not resume after the turn", || count(&s.index) == FILES.len()).await;
    s.close().await;
}

#[tokio::test]
async fn partial_note_on_find() {
    let s = open_session("touch");
    let env = Env::new();
    let code: Arc<dyn Tool> = CodeTools::new(None).tools(&session_agent()).remove(0);
    let mut cx = env.cx("c1");
    cx.index = Some(s.index.clone());
    s.index.gate().set_busy(true);
    assert!(s.index.touch("src/a.rs").unwrap());

    let mut last = String::new();
    for _ in 0..200 {
        last = run(&code, json!({"op": "find", "query": "function"}), &cx).await.content;
        if last.lines().next_back() == Some("index is filling: 1 of 4 files") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(last.lines().next_back(), Some("index is filling: 1 of 4 files"), "{last}");
    assert!(last.contains("function_0"), "the file touched is answered from: {last}");

    s.index.gate().set_busy(false);
    until("the fill did not finish", || count(&s.index) == FILES.len()).await;
    let mut done = String::new();
    for _ in 0..200 {
        done = run(&code, json!({"op": "find", "query": "function"}), &cx).await.content;
        if !done.contains("index is filling") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!done.contains("index is filling"), "the note goes when the fill is done: {done}");
    s.close().await;
}

#[tokio::test]
async fn stop_ends_the_fill() {
    let s = open_session("touch");
    s.index.gate().set_busy(true);
    assert!(s.index.touch("src/a.rs").unwrap());
    s.index.request_stop();
    s.index.gate().set_busy(false);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(count(&s.index), 1, "a stopped fill indexes no further file");
    s.close().await;
}
