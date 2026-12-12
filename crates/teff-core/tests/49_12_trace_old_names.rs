//! Trace reads a project database that still has the names from before migration 0030.

use std::path::Path;

use rusqlite::Connection;
use teff_core::protocol::SessionId;
use teff_core::trace::collect::{EntryKind, collect_connection, open_readonly};
use teff_store::rows::{self, Session};

const NEW_MIGRATION: &str = "0030_rename_batch.sql";

/// One row for each table trace reads under another name, written with the old names.
const OLD_ROWS: &str = "
INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, created_at, agent_type) VALUES ('u1', 's1', 1, 'p', 'm', 10, 5, 1, 'worker');
INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, created_at, agent_type) VALUES ('u2', 's1', 2, 'p', 'm', 20, 6, 2, 'reviewer');
INSERT INTO laya_answers (id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, created_at, judge) VALUES ('a1', 's1', 7, 'card-sha', 'the card', 'which?', 'choice', '[\"a\",\"b\"]', '[0.9,0.1]', 'a', 'full', 1, 3, 'remote');
";

fn session() -> Session {
    Session {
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
    }
}

fn migrations_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations")
}

/// The SQL file names of the `PROJECT` list, in order.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(migrations_dir().join("mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

/// A database as the release before the renames left it.
fn build_old(path: &Path) {
    let files = project_files();
    let before: Vec<_> = files.iter().take_while(|file| *file != NEW_MIGRATION).collect();
    assert!(before.len() < files.len(), "the rename migration is registered");
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for file in &before {
        let sql = std::fs::read_to_string(migrations_dir().join(file)).unwrap();
        conn.execute_batch(&sql).unwrap();
    }
    conn.pragma_update(None, "user_version", before.len() as i64).unwrap();
    rows::insert_session(&conn, &session()).unwrap();
    conn.execute_batch(OLD_ROWS).unwrap();
}

#[test]
fn trace_reads_an_unmigrated_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    let c = open_readonly(&path).unwrap();
    let trace = collect_connection(&c, &SessionId("s1".into()), dir.path()).unwrap();
    let phases: Vec<&str> = trace.summary.tokens.iter().map(|p| p.phase.as_str()).collect();
    assert_eq!(phases, ["reviewer", "worker"]);
    assert_eq!(trace.summary.judge.total, 1);
    assert_eq!(trace.timeline.iter().filter(|e| e.kind == EntryKind::Judge).count(), 1);
}
