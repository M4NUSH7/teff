//! The code index has its own file, and deleting that file loses nothing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use rusqlite::types::Value;
use teff_core::engine::DirectPipeline;
use teff_core::index::{CodeIndex, open_code};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory};
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Approvals, BuilderFn, SessionOptions, open, prepare_with};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_store::project::canonical;
use teff_store::{Db, StoreKind, StorePaths, TeffHome, rows};
use tempfile::TempDir;

/// The tables of the index; `symbols_tri%` covers the search table and its shadows.
const INDEX_OBJECTS: &str = "SELECT name FROM sqlite_master WHERE name IN ('edges', 'symbols', 'index_files', 'index_meta', 'index_mentions') OR name LIKE 'symbols_tri%' ORDER BY name";
const SYMBOLS: &str = "SELECT id, file, name FROM symbols ORDER BY id";

struct Fx {
    _tmp: TempDir,
    base: PathBuf,
    root: PathBuf,
    home: TeffHome,
    paths: StorePaths,
}

fn fx() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path()).unwrap();
    let root = base.join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn alpha_marker() {}\n").unwrap();
    std::fs::write(root.join("src/other.rs"), "pub fn beta_marker() {}\n").unwrap();
    let home = TeffHome::at_with_user_home(base.join("teff-home"), base.join("user-home"));
    home.ensure().unwrap();
    std::fs::write(home.config_toml(), "[judge]\nmode = 'off'\n[plan]\nenforce = false\n").unwrap();
    let paths = StorePaths::at(root.join(".teff").join("state"));
    Fx { _tmp: tmp, base, root, home, paths }
}

impl Fx {
    fn memory(&self) -> Arc<Db> {
        Arc::new(Db::open_as(&self.paths.memory_db(), StoreKind::Memory).unwrap())
    }

    /// The code store, filled from the tree.
    fn indexed(&self) -> (CodeIndex, Arc<Db>) {
        let store = open_code(&self.paths).unwrap();
        let index = CodeIndex::open(store.db.clone(), self.root.clone()).unwrap();
        index.rebuild().unwrap();
        (index, store.db)
    }
}

fn query(db: &Path, sql: &str) -> Vec<Vec<Value>> {
    let conn = Connection::open(db).unwrap();
    let mut stmt = conn.prepare(sql).unwrap_or_else(|e| panic!("{}: {e}", db.display()));
    let width = stmt.column_count();
    stmt.query_map([], |r| (0..width).map(|i| r.get(i)).collect::<rusqlite::Result<Vec<Value>>>())
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn application_id(db: &Path) -> i32 {
    Connection::open(db).unwrap().query_row("PRAGMA application_id", [], |r| r.get(0)).unwrap()
}

async fn until(front: &mut FrontEnd, seen: &mut Vec<Event>, stop: impl Fn(&Event) -> bool) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(60), front.events.recv())
            .await
            .unwrap_or_else(|_| panic!("no wanted event; saw {seen:?}"))
            .expect("the event channel closed");
        let done = stop(&event);
        seen.push(event);
        if done {
            return;
        }
    }
}

/// One whole session: the background build fills the index, `prompt` runs one turn; the events seen.
async fn session(f: &Fx, prompt: Option<&str>) -> Vec<Event> {
    let prepared = prepare_with(f.home.clone(), &f.root, f.paths.clone()).unwrap();
    let slot: Arc<Mutex<Option<Arc<CodeIndex>>>> = Arc::new(Mutex::new(None));
    let taken = slot.clone();
    let builder: BuilderFn = Box::new(move |b| {
        *taken.lock().unwrap() = b.index().cloned();
        b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![text_reply("done")])))));
        b.pipeline(Arc::new(DirectPipeline));
    });
    let options = SessionOptions { approvals: Approvals::DenyAll, builder: Some(builder), ..Default::default() };
    let (mut front, handle) = open(prepared, options).unwrap();
    let index = slot.lock().unwrap().take().expect("the session opened an index");

    let full = |index: &CodeIndex| {
        index.indexed_files().unwrap_or(0) == 2
            && ["alpha_marker", "beta_marker"].iter().all(|n| index.find(n, 1).is_ok_and(|s| !s.is_empty()))
    };
    let started = Instant::now();
    while !full(&index) {
        assert!(started.elapsed() < Duration::from_secs(30), "the session did not fill the index");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut seen = Vec::new();
    if let Some(text) = prompt {
        front.ops.send(Op::UserPrompt { images: Vec::new(), text: text.into() }).await.unwrap();
        until(&mut front, &mut seen, |e| matches!(e, Event::TurnEnded { .. })).await;
    }
    front.ops.send(Op::Shutdown).await.unwrap();
    until(&mut front, &mut seen, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
    drop(index);
    seen
}

#[test]
fn index_lives_in_its_own_file() {
    let f = fx();
    let memory = f.memory();
    let (index, code) = f.indexed();
    drop((index, code, memory));

    let code = f.paths.code_db();
    assert!(code.is_file(), "no code.teffdb");
    assert_eq!(application_id(&code), StoreKind::Code.application_id());
    let names = query(&code, "SELECT name FROM symbols ORDER BY name");
    assert_eq!(names, [[Value::Text("alpha_marker".into())], [Value::Text("beta_marker".into())]]);
    let stray = query(&f.paths.memory_db(), INDEX_OBJECTS);
    assert!(stray.is_empty(), "index tables in memory.teffdb: {stray:?}");
}

#[tokio::test]
async fn deleting_the_code_file_loses_nothing() {
    let f = fx();
    session(&f, Some("note this turn")).await;
    let memory = f.memory();
    MemoryStore::new(memory.clone())
        .with_root(f.root.clone())
        .insert(&NewMemory::new("the build runs from the root", MemoryType::Fact))
        .unwrap();
    memory.flush().unwrap();
    drop(memory);

    let code = f.paths.code_db();
    assert!(code.is_file(), "no code.teffdb to delete");
    let symbols = query(&code, SYMBOLS);
    assert!(!symbols.is_empty());
    let kept = [
        "SELECT id, content, symbols, created_at FROM memories ORDER BY id",
        "SELECT id, role, title, created_at, ended_at FROM sessions ORDER BY id",
        "SELECT id, session_id, turn, seq, role, content, blocks FROM messages ORDER BY id",
        "SELECT id, session_id, turn, seq, kind FROM turn_facts ORDER BY id",
    ];
    let before: Vec<Vec<Vec<Value>>> = kept.iter().map(|sql| query(&f.paths.memory_db(), sql)).collect();
    assert!(before[..3].iter().all(|rows| !rows.is_empty()), "{before:?}");

    for suffix in ["", "-wal", "-shm"] {
        let mut name = code.clone().into_os_string();
        name.push(suffix);
        if Path::new(&name).exists() {
            std::fs::remove_file(&name).unwrap();
        }
    }
    session(&f, None).await;

    assert_eq!(query(&code, SYMBOLS), symbols, "the same symbol ids");
    for (sql, rows) in kept.iter().zip(&before) {
        let after = query(&f.paths.memory_db(), sql);
        assert!(rows.iter().all(|row| after.contains(row)), "{sql}: {rows:?} became {after:?}");
    }
}

/// The names of the files set aside next to `code`.
fn set_aside(code: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(code.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_string_lossy();
            name.strip_prefix("code.teffdb.bad-").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect()
}

#[tokio::test]
async fn a_damaged_code_file_is_set_aside() {
    let f = fx();
    let code = f.paths.code_db();
    std::fs::create_dir_all(f.paths.state()).unwrap();
    let garbage = b"this is not a database. ".repeat(200);
    std::fs::write(&code, &garbage).unwrap();

    let events = session(&f, None).await;

    assert!(
        events.iter().any(|e| matches!(e, Event::StatusNote { text, .. } if text.contains("rebuilding the code index"))),
        "no status line: {events:?}"
    );
    let bad = set_aside(&code);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(std::fs::read(&bad[0]).unwrap(), garbage);
    assert_eq!(application_id(&code), StoreKind::Code.application_id());
    assert!(!query(&code, SYMBOLS).is_empty());

    // A sound SQLite file with the wrong application id is set aside as well.
    let other = StorePaths::at(f.base.join("other"));
    std::fs::create_dir_all(other.state()).unwrap();
    Connection::open(other.code_db()).unwrap().execute_batch("CREATE TABLE theirs (id INTEGER)").unwrap();
    let store = open_code(&other).unwrap();
    assert!(store.rebuilt);
    drop(store);
    assert_eq!(set_aside(&other.code_db()).len(), 1);
    assert_eq!(application_id(&other.code_db()), StoreKind::Code.application_id());
}

#[tokio::test]
async fn memory_db_has_no_index_tables() {
    let f = fx();
    session(&f, Some("note this turn")).await;
    assert!(!query(&f.paths.memory_db(), "SELECT id FROM sessions").is_empty(), "a session ran");
    let stray = query(&f.paths.memory_db(), INDEX_OBJECTS);
    assert!(stray.is_empty(), "index tables in memory.teffdb: {stray:?}");
}

#[test]
fn a_read_across_both_files() {
    let f = fx();
    let memory = f.memory();
    let (index, _code) = f.indexed();
    assert!(f.paths.code_db().is_file(), "the index is not in code.teffdb");
    let symbol = index.find("alpha_marker", 1).unwrap().remove(0).id.0;

    let made = MemoryStore::new(memory.clone())
        .with_root(f.root.clone())
        .insert(&NewMemory {
            symbols: vec![symbol.clone()],
            ..NewMemory::new("the pipeline starts in one place", MemoryType::Fact)
        })
        .unwrap();
    memory.flush().unwrap();

    let cited = query(&f.paths.memory_db(), "SELECT symbol_id, file, name FROM cited_symbols");
    assert_eq!(cited, [[Value::Text(symbol), Value::Text("src/lib.rs".into()), Value::Text("alpha_marker".into())]]);
    // The recall keys carry the symbol's file and name, so the memory is found by either.
    let (path, name): (String, String) = memory
        .read(|c| {
            Ok(c.query_row(
                "SELECT keys_path, keys_symbol FROM recall_rows WHERE id = ?1",
                [format!("mem:{}", made.id)],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert!(path.contains("src/lib.rs"), "keys_path: {path:?}");
    assert!(name.contains("alpha_marker"), "keys_symbol: {name:?}");
    let stray = query(&f.paths.memory_db(), INDEX_OBJECTS);
    assert!(stray.is_empty(), "index tables in memory.teffdb: {stray:?}");
}

#[test]
fn an_index_write_does_not_block_a_turn_write() {
    let f = fx();
    let memory = f.memory();
    let (_index, code) = f.indexed();
    memory
        .write(|tx| {
            let session = rows::Session {
                id: "s1".into(),
                parent_id: None,
                role: "orchestrator".into(),
                agent_name: None,
                provider: None,
                model: None,
                title: None,
                mode: "manual".into(),
                output_style: "efficient".into(),
                created_at: 1,
                updated_at: 1,
                ended_at: None,
                handoff_from: None,
                handoff_doc: None,
            };
            rows::insert_session(tx, &session)
        })
        .unwrap();

    let held = Connection::open(code.path()).unwrap();
    held.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    let wrote = memory.write(|tx| {
        tx.execute("INSERT INTO turn_facts (id, session_id, turn, seq, kind, created_at) VALUES ('f1', 's1', 1, 1, 'turn', 1)", [])?;
        Ok(())
    });
    let took = started.elapsed();
    held.execute_batch("ROLLBACK").unwrap();

    wrote.expect("the turn write waited behind the index write");
    assert!(took < Duration::from_secs(2), "the turn write took {took:?}");
}

#[test]
fn no_in_code_schema_step() {
    let f = fx();
    drop(open_code(&f.paths).unwrap());
    let code = f.paths.code_db();
    assert!(code.is_file(), "no code.teffdb");
    assert_eq!(application_id(&code), StoreKind::Code.application_id());

    let tables: [(&str, &[&str]); 6] = [
        ("index_files", &["path", "lang", "hash", "lines", "dirty", "refs", "error", "indexed_at", "mtime", "size"]),
        (
            "symbols",
            &["id", "file", "name", "qualified", "kind", "signature", "start_line", "end_line", "exported", "rank", "name_lc", "qual_rev"],
        ),
        ("edges", &["caller", "callee"]),
        ("index_meta", &["key", "value"]),
        ("index_mentions", &["name", "file"]),
        ("symbols_tri", &["id", "name", "qualified", "signature"]),
    ];
    for (table, columns) in tables {
        let have = query(&code, &format!("SELECT name FROM pragma_table_info('{table}')"));
        for column in columns {
            assert!(have.contains(&vec![Value::Text((*column).to_string())]), "{table}.{column} is missing: {have:?}");
        }
    }
    let triggers = query(&code, "SELECT name FROM sqlite_master WHERE type = 'trigger' ORDER BY name");
    for name in ["symbols_tri_ad", "symbols_tri_ai", "symbols_tri_au"] {
        assert!(triggers.contains(&vec![Value::Text(name.into())]), "{name}: {triggers:?}");
    }
}
