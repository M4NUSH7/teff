//! Migration 0017: the `agent_messages` table, its checks, and the two `subagent_runs` columns.

use std::collections::BTreeSet;
use std::path::Path;

use teff_store::Db;

// The first thirteen entries of the project list, through 0014_orchestrators, in list order.
const V13: [&str; 13] = [
    include_str!("../src/migrations/0001_core.sql"),
    include_str!("../src/migrations/0002_code_index.sql"),
    include_str!("../src/migrations/0003_turns.sql"),
    include_str!("../src/migrations/0004_sot.sql"),
    include_str!("../src/migrations/0010_mcp.sql"),
    include_str!("../src/migrations/0012_cache_miss.sql"),
    include_str!("../src/migrations/0005_gate.sql"),
    include_str!("../src/migrations/0008_memory.sql"),
    include_str!("../src/migrations/0011_context.sql"),
    include_str!("../src/migrations/0006_routing.sql"),
    include_str!("../src/migrations/0013_usage_detail.sql"),
    include_str!("../src/migrations/0007_subagents.sql"),
    include_str!("../src/migrations/0014_orchestrators.sql"),
];

const SESSION: &str = "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1','orchestrator','manual','efficient',1,1)";

fn open() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    (dir, db)
}

fn names(db: &Db, sql: &'static str) -> BTreeSet<String> {
    db.read(|c| {
        let mut stmt = c.prepare(sql)?;
        Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
    })
    .unwrap()
}

fn version(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap()
}

fn migration_files() -> i64 {
    std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "sql"))
        .count() as i64
}

#[test]
fn a_fresh_database_has_the_table_and_the_new_columns() {
    let (_dir, db) = open();
    assert!(names(&db, "SELECT name FROM sqlite_master WHERE type = 'table'").contains("agent_messages"));
    assert!(names(&db, "SELECT name FROM sqlite_master WHERE type = 'index'").contains("agent_messages_open"));
    let columns = names(&db, "SELECT name FROM pragma_table_info('subagent_runs')");
    assert!(columns.contains("contract") && columns.contains("audit"), "{columns:?}");
    assert_eq!(version(&db), migration_files());
    assert!(version(&db) >= 17);
}

#[test]
fn an_upgrade_from_0014_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        for sql in V13 {
            c.execute_batch(sql).unwrap();
        }
        c.execute_batch(SESSION).unwrap();
        c.execute(
            "INSERT INTO subagent_runs (agent_id, session_id, parent_session, turn, role, task_id, brief, brief_tokens)
             VALUES ('a1','s1','s1',1,'worker','k1','do it',3)",
            [],
        )
        .unwrap();
        c.pragma_update(None, "user_version", 13).unwrap();
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(version(&db), migration_files());
    let (brief, contract, audit): (String, Option<String>, Option<String>) = db
        .read(|c| {
            Ok(c.query_row("SELECT brief, contract, audit FROM subagent_runs WHERE agent_id = 'a1'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
        })
        .unwrap();
    assert_eq!((brief.as_str(), contract, audit), ("do it", None, None));
    let sessions: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))?)).unwrap();
    assert_eq!(sessions, 1);
}

fn insert(db: &Db, kind: &'static str, status: &'static str, decision: Option<&'static str>, by: Option<&'static str>) -> bool {
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO agent_messages (session_id, from_agent, to_agent, kind, subject, status, decision, decided_by, created_ms)
             VALUES ('s1','a1','orchestrator',?1,'subject',?2,?3,?4,1)",
            (kind, status, decision, by),
        )?;
        Ok(())
    })
    .is_ok()
}

#[test]
fn every_check_constraint_rejects_a_bad_value() {
    let (_dir, db) = open();
    db.write(|tx| Ok(tx.execute_batch(SESSION)?)).unwrap();
    for kind in ["question", "deviation", "progress", "needs_override", "redirect", "stop"] {
        assert!(insert(&db, kind, "open", None, None), "{kind}");
    }
    for status in ["open", "answered", "expired", "cancelled"] {
        assert!(insert(&db, "question", status, None, None), "{status}");
    }
    for decision in ["answer", "approve", "deny", "adjust"] {
        assert!(insert(&db, "question", "answered", Some(decision), None), "{decision}");
    }
    for by in ["judge", "orchestrator", "user", "default"] {
        assert!(insert(&db, "question", "answered", None, Some(by)), "{by}");
    }
    assert!(!insert(&db, "chat", "open", None, None), "bad kind");
    assert!(!insert(&db, "question", "pending", None, None), "bad status");
    assert!(!insert(&db, "question", "answered", Some("maybe"), None), "bad decision");
    assert!(!insert(&db, "question", "answered", None, Some("agent")), "bad decided_by");
}

#[test]
fn a_message_needs_an_existing_session() {
    let (_dir, db) = open();
    assert!(!insert(&db, "question", "open", None, None));
}
