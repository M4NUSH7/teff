//! The session-start memory note counts only what existed when the session started.

use std::sync::Arc;
use std::time::Duration;

use teff_core::memory::check::{run_checks, start_note};
use teff_core::protocol::Event;
use teff_store::{Db, now_ms};

fn setup() -> (tempfile::TempDir, Arc<Db>) {
    let root = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&root.path().join("teff.db")).unwrap());
    sql(
        &db,
        "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
              VALUES ('s', 'main', 'build', 'text', 1, 1)",
    );
    (root, db)
}

fn sql(db: &Db, sql: &str) {
    let sql = sql.to_string();
    db.write(move |tx| {
        tx.execute_batch(&sql)?;
        Ok(())
    })
    .unwrap();
}

fn decision(db: &Db, at: i64) {
    sql(
        db,
        &format!(
            "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at)
                 VALUES ('d', 's', 1, 'request', NULL, {at}, {at})"
        ),
    );
}

/// Every note `start_note` sends: the channel closes when its task has ended.
async fn notes(db: Arc<Db>, root: &std::path::Path) -> Vec<String> {
    let (send, mut receive) = tokio::sync::mpsc::channel(4);
    let task = start_note(db, root.into(), send);
    tokio::time::timeout(Duration::from_secs(10), task).await.unwrap().unwrap();
    let mut notes = Vec::new();
    while let Some(event) = receive.recv().await {
        match event {
            Event::StatusNote { key, text } if key == "memory" => notes.push(text),
            other => panic!("unexpected event: {other:?}"),
        }
    }
    notes
}

#[tokio::test]
async fn a_decision_created_after_the_call_sends_no_note() {
    let (root, db) = setup();
    decision(&db, now_ms() + 60_000);
    assert!(run_checks(&db, root.path()).unwrap().gaps() > 0, "run_checks counts every row");
    assert!(notes(db, root.path()).await.is_empty());
}

#[tokio::test]
async fn a_decision_created_before_the_call_sends_one_note() {
    let (root, db) = setup();
    decision(&db, now_ms() - 60_000);
    let gaps = run_checks(&db, root.path()).unwrap().gaps();
    assert_eq!(notes(db, root.path()).await, [format!("memory: {gaps} gaps (teff memory check)")]);
}

#[tokio::test]
async fn later_turn_and_memory_rows_send_no_note() {
    let (root, db) = setup();
    let at = now_ms() + 60_000;
    sql(
        &db,
        &format!(
            "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, created_at)
                 VALUES ('f', 's', 1, 1, 'tool', 'read', {at});
             INSERT INTO turn_summaries (session_id, turn, status, summary, created_at)
                 VALUES ('s', 1, 'FAILURE', 'Failed', {at});
             INSERT INTO memories (id, content, type, created_at, updated_at)
                 VALUES ('m', 'A fact', 'fact', {at}, {at})"
        ),
    );
    let report = run_checks(&db, root.path()).unwrap();
    for name in ["turns_without_summary", "compile_summaries", "memories_without_source"] {
        let line = report.lines.iter().find(|line| line.name == name).unwrap();
        assert_eq!(line.count, Some(1), "{name}");
    }
    assert!(notes(db, root.path()).await.is_empty());
}
