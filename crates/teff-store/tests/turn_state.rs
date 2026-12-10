//! Migration 0018: the `turn_state` table.

use std::path::Path;

use teff_store::rows::{self, Session};
use teff_store::{Db, new_id, now_ms};

fn session() -> Session {
    let now = now_ms();
    Session {
        id: new_id(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: now,
        updated_at: now,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    }
}

/// The SQL file names of the `PROJECT` list, in order.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap().to_string())
        .collect()
}

fn insert(db: &Db, session: &str, turn: u32, mode: &str) {
    let (session, mode) = (session.to_string(), mode.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT OR REPLACE INTO turn_state
               (session_id, turn, created_ms, role, mode, model, effort, output_style,
                plan_enforce, git_push, branch, context_used, prefix_sha, tools_sha,
                prefix_tokens, settings_sha)
             VALUES (?1, ?2, 1, 'orchestrator', ?3, NULL, NULL, 'efficient', 1, NULL, NULL, NULL,
                'p', 't', 10, 's')",
            (session, turn, mode),
        )?;
        Ok(())
    })
    .unwrap();
}

fn modes(db: &Db, session: &str) -> Vec<(u32, String)> {
    let session = session.to_string();
    db.read(move |c| {
        let mut stmt = c.prepare("SELECT turn, mode FROM turn_state WHERE session_id = ?1 ORDER BY turn")?;
        let rows = stmt
            .query_map([session], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[test]
fn a_fresh_database_has_turn_state_at_the_last_version() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    let files = project_files();
    assert_eq!(version, files.len() as i64);
    assert!(files.iter().any(|f| f == "0018_turn_state.sql"), "0018 is in the list");
    let table: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'turn_state'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(table, 1);
}

#[test]
fn a_second_row_for_the_same_turn_replaces_the_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let s = session();
    let copy = s.clone();
    db.write(move |tx| rows::insert_session(tx, &copy)).unwrap();
    insert(&db, &s.id, 1, "manual");
    insert(&db, &s.id, 2, "manual");
    insert(&db, &s.id, 1, "auto");
    assert_eq!(modes(&db, &s.id), vec![(1, "auto".to_string()), (2, "manual".to_string())]);
}

#[test]
fn upgrading_from_the_0017_shape_keeps_existing_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let files = project_files();
    let at = files.iter().position(|f| f == "0018_turn_state.sql").expect("0018 is in the list");
    let before = &files[..at];
    assert_eq!(before.last().map(String::as_str), Some("0017_agent_messages.sql"));
    let s = session();
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        for file in before {
            let sql = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations").join(file)).unwrap();
            conn.execute_batch(&sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before.len() as i64).unwrap();
        rows::insert_session(&conn, &s).unwrap();
    }
    let db = Db::open(&path).unwrap();
    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    assert_eq!(version, files.len() as i64);
    let id = s.id.clone();
    assert_eq!(db.read(|c| rows::session(c, &id)).unwrap(), Some(s.clone()));
    insert(&db, &s.id, 1, "manual");
    assert_eq!(modes(&db, &s.id).len(), 1);
}

#[test]
fn harness_column_defaults_to_empty_overrides_and_keeps_json_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let s = session();
    {
        let db = Db::open(&path).unwrap();
        let copy = s.clone();
        db.write(move |tx| rows::insert_session(tx, &copy)).unwrap();
        insert(&db, &s.id, 1, "manual");
        let controls: String = db.read(|c| Ok(c.query_row("SELECT harness FROM turn_state", [], |r| r.get(0))?)).unwrap();
        assert_eq!(controls, "{}");
        db.write(|tx| {
            tx.execute("UPDATE turn_state SET harness = ?1", [r#"{"cut":false,"prompt":{"sot":false}}"#])?;
            Ok(())
        }).unwrap();
    }
    let db = Db::open(&path).unwrap();
    let controls: String = db.read(|c| Ok(c.query_row("SELECT harness FROM turn_state", [], |r| r.get(0))?)).unwrap();
    assert_eq!(controls, r#"{"cut":false,"prompt":{"sot":false}}"#);
}
