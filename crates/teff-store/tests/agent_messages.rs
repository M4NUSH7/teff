//! Migration 0017: the `agent_messages` table, its checks, and the two `subagent_runs` columns.

use std::collections::BTreeSet;

use teff_store::Db;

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

#[test]
fn a_fresh_database_has_the_table_and_the_new_columns() {
    let (_dir, db) = open();
    assert!(names(&db, "SELECT name FROM sqlite_master WHERE type = 'table'").contains("agent_messages"));
    assert!(names(&db, "SELECT name FROM sqlite_master WHERE type = 'index'").contains("agent_messages_open"));
    let columns = names(&db, "SELECT name FROM pragma_table_info('subagent_runs')");
    assert!(columns.contains("contract") && columns.contains("audit"), "{columns:?}");
    assert!(version(&db) >= 17);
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
