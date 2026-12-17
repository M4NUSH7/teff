//! Every memory row has a record of who wrote it; a row without one is never given to the model, and a memory can end on a date (51-02).

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/memory_support.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use commands_common::{Env, command, errors, findings, finish, start};
use rusqlite::Connection;
use support::{asker, count, open_db, yes};
use teff_core::config::RecallWeights;
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::cards::MemCard;
use teff_core::memory::harness_lookups::plan_notes;
use teff_core::memory::ledger::{Known, Writer, known};
use teff_core::memory::lookup;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::route::Scope;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval, Trust, VerifyState};
use teff_core::session::Approvals;
use teff_core::sha::sha256_hex;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_store::{Db, now_ms};

const PROMPT: &str = "how should I format Go files with tabs?";
const PATH: &str = "src/login.rs";
const DAY: i64 = 86_400_000;

/// A pipeline that answers every question with one fixed packet.
struct Fake(AskAnswer);

impl AskPipeline for Fake {
    fn ask(&self, _req: &AskRequest, _budget_tokens: usize) -> Result<AskAnswer, String> {
        Ok(self.0.clone())
    }
}

/// A packet that names the memories `ids` (without the `mem:` prefix).
fn packet(ids: &[&str]) -> AskAnswer {
    let items: Vec<PacketItem> = ids
        .iter()
        .map(|id| PacketItem {
            id: format!("mem:{id}"),
            date: "2026-01-01".into(),
            kind: "memory".into(),
            cite: "current".into(),
            commit: None,
            lines: vec![format!("line of {id}")],
        })
        .collect();
    let blocks: Vec<String> = ids.iter().map(|id| format!("mem:{id} | 2026-01-01 | memory | cite: current\n> line of {id}")).collect();
    AskAnswer {
        packet: Packet { items, coverage: Coverage { searched: 4, candidates: 2, passed: 2 }, no_record: false },
        text: format!("Memory records (searched 4, candidates 2, passed 2):\n{}", blocks.join("\n")),
    }
}

/// What the memories section says when the pipeline offers `ids`; `None` when nothing may be given to the model.
async fn injected(store: &Arc<MemoryStore>, ids: &[&str]) -> Option<String> {
    let part = Retrieval::new(store.clone(), Some(asker(|_, _| yes())), 1500).with_pipeline(Arc::new(Fake(packet(ids))));
    part.build(PROMPT).await
}

/// Rows of a query as strings (`NULL` for null).
fn strings(db: &Db, sql: &str) -> Vec<Vec<String>> {
    use rusqlite::types::ValueRef;
    db.flush().unwrap();
    db.read(|c| {
        let mut query = c.prepare(sql)?;
        let n = query.column_count();
        let cells = |r: &rusqlite::Row<'_>| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        ValueRef::Null => "NULL".to_string(),
                        ValueRef::Integer(v) => v.to_string(),
                        ValueRef::Real(v) => v.to_string(),
                        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                        ValueRef::Blob(_) => "blob".to_string(),
                    })
                })
                .collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        Ok(query.query_map([], cells)?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

/// The ledger rows of memory `id` as `action, writer, session, turn, content hash, quote`, oldest first.
fn ledger(db: &Db, id: &str) -> Vec<Vec<String>> {
    strings(
        db,
        &format!(
            "SELECT action, writer, coalesce(session_id, 'NULL'), coalesce(CAST(turn AS TEXT), 'NULL'), coalesce(content_sha, 'NULL'), coalesce(quote, 'NULL')
             FROM memory_ledger WHERE memory_id = '{id}' ORDER BY seq"
        ),
    )
}

/// A memory written past teff: straight into the table, no ledger row.
fn raw(db: &Db, id: &str, content: &str, tag: &str, trust: &str) {
    let (id, content, tag, trust) = (id.to_string(), content.to_string(), format!("[\"{tag}\"]"), trust.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO memories (id, content, type, sources, sot_tags, trust, created_at, updated_at) VALUES (?1, ?2, 'fact', '[]', ?3, ?4, ?5, ?5)",
            (id, content, tag, trust, now_ms()),
        )?;
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
}

/// A memory written by teff and so signed in the ledger.
fn signed(store: &MemoryStore, content: &str, writer: Writer) -> String {
    let mut n = NewMemory::new(content, MemoryType::Fact).by(writer);
    n.sot_tags = vec!["GATE".to_string()];
    store.insert(&n).unwrap().id
}

fn rig() -> (tempfile::TempDir, Arc<Db>, Arc<MemoryStore>) {
    let (tmp, db) = open_db();
    let store = Arc::new(MemoryStore::new(db.clone()));
    (tmp, db, store)
}

#[test]
fn insert_writes_one_ledger_row() {
    let (_tmp, db, store) = rig();
    let mut n = NewMemory::new("Go files use tabs", MemoryType::Convention).by(Writer::Scribe);
    n.sources = vec!["turn:s1:4".to_string()];
    n.why = Some("the style guide says so".to_string());
    let id = store.insert(&n).unwrap().id;
    let rows = ledger(&db, &id);
    assert_eq!(rows.len(), 1, "one insert, one ledger row: {rows:?}");
    let row = &rows[0];
    assert_eq!((row[0].as_str(), row[1].as_str()), ("insert", "scribe"), "{row:?}");
    assert_eq!((row[2].as_str(), row[3].as_str()), ("s1", "4"), "the session and turn of the cited turn: {row:?}");
    assert_eq!(row[4], sha256_hex("Go files use tabs".as_bytes()), "the hash of the content: {row:?}");
    assert_eq!(row[5], "the style guide says so", "the quote of the source: {row:?}");
    assert_eq!(known(&db, &id), Known::Yes);
}

#[test]
fn row_and_ledger_are_one_transaction() {
    let (_tmp, db, store) = rig();
    let refuse = "CREATE TRIGGER ledger_refuses BEFORE INSERT ON memory_ledger BEGIN SELECT RAISE(ABORT, 'ledger refused'); END;";
    db.write(move |tx| {
        tx.execute_batch(refuse)?;
        Ok(())
    })
    .unwrap();
    let outcome = store.insert(&NewMemory::new("Go files use tabs", MemoryType::Convention).by(Writer::User));
    assert!(outcome.is_err(), "a ledger row that cannot be written fails the insert");
    assert_eq!(count(&db, "SELECT count(*) FROM memories"), 0, "no memory without its ledger row");
    db.write(|tx| {
        tx.execute_batch("DROP TRIGGER ledger_refuses;")?;
        Ok(())
    })
    .unwrap();
    let id = signed(&store, "Go files use tabs", Writer::User);
    db.write(move |tx| {
        tx.execute_batch(refuse)?;
        Ok(())
    })
    .unwrap();
    assert!(store.rename(&id, "Go files use spaces").is_err(), "the same holds for a rename");
    let content = store.get(&id).unwrap().unwrap().content;
    assert_eq!(content, "Go files use tabs", "the content did not change without its ledger row");
}

#[tokio::test]
async fn raw_row_is_not_injected() {
    let (_tmp, db, store) = rig();
    let good = signed(&store, "Go files use tabs", Writer::User);
    raw(&db, "raw-0001", "Go files use spaces", "GATE", "model");
    assert_eq!(known(&db, "raw-0001"), Known::No, "no ledger row, no trust");
    assert_eq!(known(&db, &good), Known::Yes);
    let only_raw = injected(&store, &["raw-0001"]).await;
    assert_eq!(only_raw, None, "a row that skipped teff never reaches a prompt");
    let mixed = injected(&store, &["raw-0001", &good]).await.expect("the signed row is still given");
    assert!(mixed.contains(&format!("mem:{good}")), "{mixed}");
    assert!(!mixed.contains("raw-0001"), "the raw row is left out: {mixed}");
    assert!(store.get("raw-0001").unwrap().is_some(), "a refused row is not deleted");
}

#[tokio::test]
async fn changed_content_is_not_injected() {
    let (_tmp, db, store) = rig();
    let id = signed(&store, "Go files use tabs", Writer::User);
    assert!(injected(&store, &[&id]).await.is_some(), "a signed row is given");
    let (changed, key) = ("Go files use spaces".to_string(), id.clone());
    db.write(move |tx| {
        tx.execute("UPDATE memories SET content = ?1 WHERE id = ?2", (changed, key))?;
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
    assert_eq!(known(&db, &id), Known::Changed, "the content no longer matches its newest ledger row");
    assert_eq!(injected(&store, &[&id]).await, None, "a row changed outside teff is not given");
    store.rename(&id, "Go files use spaces").unwrap();
    assert_eq!(known(&db, &id), Known::Yes, "a change through teff is signed again");
    assert!(injected(&store, &[&id]).await.is_some());
    assert_eq!(ledger(&db, &id).len(), 2, "an insert row and an update row");
}

/// The migration files of the project database, in order, from the store crate.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

/// A database as v0.3.0 left it: migrated through 0030, three memories written without a ledger.
fn build_old(path: &Path) {
    let files = project_files();
    let last = files.iter().position(|f| f == "0030_rename_batch.sql").expect("the last migration of v0.3.0 is registered") + 1;
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for file in &files[..last] {
        let sql = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations").join(file)).unwrap();
        conn.execute_batch(&sql).unwrap();
    }
    conn.pragma_update(None, "user_version", last as i64).unwrap();
    conn.execute_batch(
        "INSERT INTO memories (id, content, type, sources, created_at, updated_at, trust) VALUES ('old-0001', 'Go files use tabs', 'convention', '[]', 1000, 1000, 'user');
         INSERT INTO memories (id, content, type, sources, created_at, updated_at, trust, origin) VALUES ('old-0002', 'Tests run with cargo accept', 'decision', '[]', 2000, 2000, 'imported', 'other-project');
         INSERT INTO memories (id, content, type, sources, created_at, updated_at, trust, why) VALUES ('old-0003', 'The cache lives in one file', 'fact', '[\"init\"]', 3000, 3000, 'model', 'one file is easy to copy');",
    )
    .unwrap();
}

#[tokio::test]
async fn old_rows_still_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    let old = ["old-0001", "old-0002", "old-0003"];
    for id in old {
        assert_eq!(known(&db, id), Known::Yes, "{id} was written by v0.3.0 and stays usable");
        let rows = ledger(&db, id);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0][0].as_str(), rows[0][1].as_str(), rows[0][4].as_str()), ("import", "import", "NULL"), "the migration imported {id}: {rows:?}");
    }
    let store = Arc::new(MemoryStore::new(db.clone()));
    let all = injected(&store, &old).await.expect("every old memory is given to the model");
    assert!(old.iter().all(|id| all.contains(&format!("mem:{id}"))), "{all}");

    // The import row is not a blanket pass: a row written past teff after the upgrade is refused.
    raw(&db, "new-0001", "Go files use spaces", "GATE", "model");
    assert_eq!(known(&db, "new-0001"), Known::No, "a row added after the upgrade needs its own ledger row");
    assert_eq!(injected(&store, &["new-0001"]).await, None);

    // Teff's own change to an old row signs it again.
    store.rename("old-0002", "Tests run with cargo accept and clippy").unwrap();
    assert_eq!(known(&db, "old-0002"), Known::Yes);
    let rows = ledger(&db, "old-0002");
    assert_eq!(rows.iter().map(|r| r[0].as_str()).collect::<Vec<_>>(), ["import", "update"], "{rows:?}");
    assert_eq!(rows[1][4], sha256_hex("Tests run with cargo accept and clippy".as_bytes()), "{rows:?}");
}

#[tokio::test]
async fn accept_makes_a_row_known() {
    let env = Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let db = Arc::new(env.db());
    let store = Arc::new(MemoryStore::new(db.clone()));
    raw(&db, "raw-0001", "Go files use tabs", "GATE", "model");
    raw(&db, "imp-0001", "Tests run with cargo accept", "GATE", "imported");
    let known_id = signed(&store, "Another fact about the cache", Writer::Tool);

    assert_eq!(injected(&store, &["raw-0001"]).await, None, "an unsigned row is not given");
    let listed = findings(&command(&mut front, "memory", "list").await).join("\n");
    assert!(listed.contains("unsigned"), "/memory shows why a row is refused: {listed}");

    let said = command(&mut front, "memory", "accept raw-0001").await;
    assert!(errors(&said).is_empty(), "a refused row of any origin can be accepted: {:?}", errors(&said));
    assert_eq!(known(&db, "raw-0001"), Known::Yes);
    let rows = ledger(&db, "raw-0001");
    assert_eq!(rows.last().map(|r| r[1].as_str()), Some("user"), "the accept is written by the user: {rows:?}");
    let text = injected(&store, &["raw-0001"]).await.expect("the next prompt has it");
    assert!(text.contains("mem:raw-0001"), "{text}");
    let listed = findings(&command(&mut front, "memory", "list").await).join("\n");
    let marked = |id: &str| listed.lines().any(|l| l.contains(id) && l.contains("unsigned"));
    assert!(!marked("raw-0001"), "the accepted row lost its mark: {listed}");
    assert!(marked("imp-0001"), "the other row keeps it: {listed}");

    let said = command(&mut front, "memory", "accept imp-0001").await;
    assert!(errors(&said).is_empty(), "{:?}", errors(&said));
    let trust = store.get("imp-0001").unwrap().unwrap().trust;
    assert_eq!((trust, known(&db, "imp-0001")), (Trust::User, Known::Yes), "an imported memory becomes a trusted one and is known");

    let said = command(&mut front, "memory", &format!("accept {known_id}")).await;
    assert!(errors(&said).iter().any(|e| e.contains("is not an imported memory")), "a signed row that is not imported keeps its error: {said:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn expire_ends_a_row() {
    let env = Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let db = Arc::new(env.db());
    let store = Arc::new(MemoryStore::new(db.clone()));
    let id = signed(&store, "Go files use tabs", Writer::User);
    assert!(injected(&store, &[&id]).await.is_some());

    let said = command(&mut front, "memory", &format!("expire {id} 30")).await;
    assert!(errors(&said).is_empty(), "{:?}", errors(&said));
    let until = store.get(&id).unwrap().unwrap().valid_to.expect("valid_to is set");
    assert!(until > now_ms() + 29 * DAY && until < now_ms() + 31 * DAY, "30 days from now: {until}");
    assert!(injected(&store, &[&id]).await.is_some(), "a row that has not ended is given");

    let said = command(&mut front, "memory", &format!("expire {id} 0")).await;
    assert!(errors(&said).is_empty(), "{:?}", errors(&said));
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(injected(&store, &[&id]).await, None, "a row past valid_to is not given");
    assert!(store.get(&id).unwrap().is_some(), "nothing is deleted");
    let shown = [findings(&command(&mut front, "memory", "list").await), findings(&command(&mut front, "memory", &format!("show {id}")).await)]
        .concat()
        .join("\n");
    assert!(shown.contains("ended"), "/memory shows the row as ended: {shown}");

    let said = command(&mut front, "memory", &format!("expire {id} never")).await;
    assert!(errors(&said).is_empty(), "{:?}", errors(&said));
    assert_eq!(store.get(&id).unwrap().unwrap().valid_to, None, "never clears valid_to");
    assert!(injected(&store, &[&id]).await.is_some(), "never brings it back");
    let shown = findings(&command(&mut front, "memory", "list").await).join("\n");
    assert!(!shown.contains("ended"), "{shown}");
    finish(front, handle).await;
}

#[test]
fn ledger_refuses_update_and_delete() {
    let (_tmp, db, store) = rig();
    let id = signed(&store, "Go files use tabs", Writer::User);
    assert_eq!(ledger(&db, &id).len(), 1, "the insert wrote its row");
    let key = id.clone();
    let update = db.write(move |tx| {
        tx.execute("UPDATE memory_ledger SET writer = 'scribe' WHERE memory_id = ?1", [key])?;
        Ok(())
    });
    let key = id.clone();
    let delete = db.write(move |tx| {
        tx.execute("DELETE FROM memory_ledger WHERE memory_id = ?1", [key])?;
        Ok(())
    });
    assert!(update.is_err_and(|e| e.to_string().contains("append-only")), "an update is refused");
    assert!(delete.is_err_and(|e| e.to_string().contains("append-only")), "a delete is refused");
    assert_eq!(ledger(&db, &id)[0][1], "user", "the row is as it was written");
}

fn scope(tags: &[&str]) -> Scope {
    Scope { tags: tags.iter().map(|t| t.to_string()).collect(), ..Scope::default() }
}

fn ids(cards: &[MemCard]) -> Vec<String> {
    cards.iter().map(|c| c.id.clone()).collect()
}

#[test]
fn lookups_apply_the_same_rule() {
    let (_tmp, db, store) = rig();
    let good = signed(&store, "Login lookups are cached per session", Writer::User);
    raw(&db, "raw-0001", "Login tokens never expire", "GATE", "model");
    // The harness lookup reads the paths of decision rows, so both rows get the same recall keys.
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    for id in [good.as_str(), "raw-0001"] {
        let row = RecallRow {
            id: format!("mem:{id}"),
            kind: RecallKind::Memory,
            at: 1_000,
            line: format!("line of {id}"),
            body: String::new(),
            keys: Keys { path: PATH.into(), tag: "GATE".into(), meta: "memory decision status:fresh".into(), ..Keys::default() },
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: format!("mem:{id}"),
            valid_from: Some(1_000),
            valid_to: None,
        };
        index.upsert(&row).unwrap();
    }
    let typed = lookup::latest(&db, &scope(&["GATE"]), 5).unwrap();
    assert_eq!(ids(&typed), [format!("mem:{good}")], "the typed lookup leaves the raw row out");
    let notes = plan_notes(&db, &[PATH.to_string()]);
    assert_eq!(notes.len(), 1, "the harness lookup leaves the raw row out: {notes:?}");
    assert!(notes[0].contains(&good) && !notes[0].contains("raw-0001"), "{notes:?}");
}

/// Every `.rs` file under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The places under `crates/*/src` that build a `NewMemory` and do not name a writer in the lines that follow.
fn unnamed_builders() -> Vec<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates).unwrap().flatten() {
        rust_files(&entry.path().join("src"), &mut files);
    }
    let mut found = Vec::new();
    for file in files.iter().filter(|f| !f.ends_with("memory/store.rs")) {
        let Ok(text) = std::fs::read_to_string(file) else { continue };
        for pattern in ["NewMemory::new(", "NewMemory {"] {
            for (at, _) in text.match_indices(pattern) {
                let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
                let line = text[start..].lines().next().unwrap_or("");
                if line.trim_start().starts_with("//") || line.contains("pub struct") || line.contains("impl NewMemory") {
                    continue;
                }
                let tail: Vec<&str> = text[at..].lines().take(12).collect();
                if !tail.join("\n").contains(".by(") {
                    found.push(format!("{}: {}", file.display(), line.trim()));
                }
            }
        }
    }
    found
}

#[test]
fn every_writer_is_named() {
    let (_tmp, db, store) = rig();
    let paths = [(Writer::User, "user"), (Writer::Scribe, "scribe"), (Writer::Compiler, "compiler"), (Writer::Tool, "tool"), (Writer::Import, "import")];
    for (writer, name) in paths {
        let id = signed(&store, &format!("A fact written by the {name}"), writer);
        let rows = ledger(&db, &id);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0][1], name, "one insert through the {name} path: {rows:?}");
    }
    let id = store.insert(&NewMemory::new("A fact with no writer named", MemoryType::Fact)).unwrap().id;
    assert_eq!(ledger(&db, &id)[0][1], "unnamed", "a row built with no `.by` is unnamed");
    let offenders = unnamed_builders();
    assert!(offenders.is_empty(), "every place that builds a NewMemory under crates/*/src names its writer: {offenders:#?}");
}
