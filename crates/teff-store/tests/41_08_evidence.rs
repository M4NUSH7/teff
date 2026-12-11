//! The append-only evidence table: rows, hashes, refusals and who may write it.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use teff_store::evidence::{EvidenceRow, output_sha256, record, rows_for, rows_of};
use teff_store::rows::{self, Session};
use teff_store::{Db, StoreError, new_id, now_ms};

const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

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

fn open() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    (dir, db)
}

fn with_session(db: &Db) -> String {
    let s = session();
    let id = s.id.clone();
    db.write(move |tx| {
        rows::insert_session(tx, &s)?;
        Ok(())
    })
    .unwrap();
    id
}

fn row(session: &str, milestone: Option<&str>, started_ms: i64) -> EvidenceRow {
    EvidenceRow {
        id: String::new(),
        session: session.into(),
        turn: 3,
        milestone: milestone.map(str::to_owned),
        command: "cargo test".into(),
        exit_code: Some(1),
        output_sha256: output_sha256(b"abc"),
        output_blob: b"abc".to_vec(),
        commit: Some("0123abc".into()),
        started_ms,
        finished_ms: started_ms + 5,
    }
}

fn count(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))?)).unwrap()
}

fn project_files() -> Vec<String> {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

fn rust_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            rust_files(&entry.unwrap().path(), out);
        }
    } else if path.extension().is_some_and(|e| e == "rs") {
        out.push(path.to_path_buf());
    }
}

#[test]
fn a_recorded_row_reads_back_whole() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    let input = row(&sid, Some("m1"), 100);
    let id = record(&db, &input).unwrap();
    assert!(!id.is_empty());
    let rows = rows_of(&db, &sid).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0], EvidenceRow { id, ..input });
    let bare = EvidenceRow { milestone: None, exit_code: None, commit: None, output_blob: Vec::new(), ..row(&sid, None, 200) };
    record(&db, &bare).unwrap();
    let back = rows_of(&db, &sid).unwrap();
    assert_eq!(back[1], EvidenceRow { id: back[1].id.clone(), ..bare });
}

#[test]
fn an_empty_id_gets_a_new_one_and_a_given_id_is_kept() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    let made = record(&db, &row(&sid, None, 10)).unwrap();
    assert_eq!(made.len(), 32);
    let given = record(&db, &EvidenceRow { id: "given-id".into(), ..row(&sid, None, 20) }).unwrap();
    assert_eq!(given, "given-id");
    let ids: Vec<String> = rows_of(&db, &sid).unwrap().into_iter().map(|r| r.id).collect();
    assert_eq!(ids, [made, "given-id".to_string()]);
}

#[test]
fn rows_for_filters_by_milestone_and_orders_oldest_first() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    let other = with_session(&db);
    record(&db, &EvidenceRow { command: "late".into(), ..row(&sid, Some("m1"), 30) }).unwrap();
    record(&db, &EvidenceRow { command: "elsewhere".into(), ..row(&sid, Some("m2"), 10) }).unwrap();
    record(&db, &EvidenceRow { command: "early".into(), ..row(&sid, Some("m1"), 20) }).unwrap();
    record(&db, &EvidenceRow { command: "foreign".into(), ..row(&other, Some("m1"), 5) }).unwrap();
    let commands = |rows: Vec<EvidenceRow>| rows.into_iter().map(|r| r.command).collect::<Vec<_>>();
    assert_eq!(commands(rows_for(&db, &sid, "m1").unwrap()), ["early", "late"]);
    assert_eq!(commands(rows_for(&db, &sid, "m2").unwrap()), ["elsewhere"]);
    assert!(rows_for(&db, &sid, "m3").unwrap().is_empty());
    assert_eq!(commands(rows_of(&db, &sid).unwrap()), ["elsewhere", "early", "late"]);
}

#[test]
fn from_output_hashes_all_and_keeps_the_tail() {
    let output = b"0123456789";
    let whole: String = Sha256::digest(output).iter().map(|b| format!("{b:02x}")).collect();
    let cut = EvidenceRow::from_output("s", 2, Some("m1"), "ls", Some(0), output, 4, Some("abc"), 7, 9);
    assert_eq!(cut.output_sha256, whole);
    assert_eq!(cut.output_blob, b"6789");
    assert!(cut.id.is_empty());
    assert_eq!((cut.session.as_str(), cut.turn, cut.milestone.as_deref(), cut.command.as_str()), ("s", 2, Some("m1"), "ls"));
    assert_eq!((cut.exit_code, cut.commit.as_deref(), cut.started_ms, cut.finished_ms), (Some(0), Some("abc"), 7, 9));
    let kept = EvidenceRow::from_output("s", 2, None, "ls", None, output, 10, None, 7, 9);
    assert_eq!(kept.output_blob, output);
    assert_eq!(kept.output_sha256, whole);
    let roomy = EvidenceRow::from_output("s", 2, None, "ls", None, output, 100, None, 7, 9);
    assert_eq!(roomy.output_blob, output);
}

#[test]
fn output_sha256_of_abc_is_the_known_digest() {
    assert_eq!(output_sha256(b"abc"), ABC);
}

#[test]
fn invalid_rows_are_refused_before_writing() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    let bad = [
        EvidenceRow { command: String::new(), ..row(&sid, None, 10) },
        EvidenceRow { output_sha256: "a".repeat(63), ..row(&sid, None, 10) },
        EvidenceRow { output_sha256: ABC.to_uppercase(), ..row(&sid, None, 10) },
        EvidenceRow { started_ms: 50, finished_ms: 49, ..row(&sid, None, 10) },
    ];
    for input in &bad {
        let err = record(&db, input).unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)), "{err:?}");
    }
    assert_eq!(count(&db), 0);
    assert!(rows_of(&db, &sid).unwrap().is_empty());
}

#[test]
fn an_update_is_refused() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    record(&db, &row(&sid, None, 10)).unwrap();
    let err = db.write(|tx| Ok(tx.execute("UPDATE evidence SET exit_code = 0", [])?)).unwrap_err();
    assert!(err.to_string().contains("evidence rows are append-only"), "{err}");
    assert_eq!(rows_of(&db, &sid).unwrap()[0].exit_code, Some(1));
}

#[test]
fn a_delete_is_refused() {
    let (_dir, db) = open();
    let sid = with_session(&db);
    record(&db, &row(&sid, None, 10)).unwrap();
    let err = db.write(|tx| Ok(tx.execute("DELETE FROM evidence", [])?)).unwrap_err();
    assert!(err.to_string().contains("evidence rows are append-only"), "{err}");
    assert_eq!(count(&db), 1);
}

#[test]
fn an_unknown_session_is_refused() {
    let (_dir, db) = open();
    assert!(record(&db, &row("no-such-session", None, 10)).is_err());
    assert_eq!(count(&db), 0);
    assert!(rows_of(&db, "no-such-session").unwrap().is_empty());
}

#[test]
fn the_evidence_migration_is_named_and_append_only() {
    let files = project_files();
    let named: Vec<_> = files.iter().filter(|f| f.ends_with("_evidence.sql")).collect();
    assert_eq!(named.len(), 1, "{files:?}");
    let sql = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations").join(named[0])).unwrap();
    assert!(sql.contains("evidence_no_update") && sql.contains("evidence_no_delete"), "{sql}");
    assert!(sql.contains("evidence rows are append-only"));
}

#[test]
fn no_model_reachable_code_writes_evidence() {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-core/src");
    let mut files = Vec::new();
    for entry in fs::read_dir(&core).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if ["tools", "subagents"].contains(&name.as_str()) || name.starts_with("mcp") || name.starts_with("hooks") {
            rust_files(&path, &mut files);
        }
    }
    assert!(!files.is_empty(), "the scan found no file under {}", core.display());
    let hits: Vec<String> = files
        .iter()
        .filter(|p| fs::read_to_string(p).unwrap().contains("evidence::record"))
        .map(|p| p.display().to_string())
        .collect();
    assert!(hits.is_empty(), "model-reachable code calls evidence::record: {hits:?}");
    let own = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/evidence.rs")).unwrap();
    assert!(own.contains("INSERT INTO evidence"), "the writer of the table is in evidence.rs");
}
