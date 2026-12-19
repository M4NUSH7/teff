//! The saved kernel state: one row per session, the writer lease, the pause flag, and a log that is never rewritten.

use std::fs;
use std::path::Path;

use teff_core::kernel::types::{KernelState, PauseReason, Size, Stage};
use teff_store::rows::{self, Message, Session};
use teff_store::{Db, now_ms};

/// A hit the scan accepts, as `crates/<crate>/src/<file>:<line>`: only the origin flag of a stored message (M1).
const ALLOWED: &[&str] = &["crates/teff-store/src/rows.rs:98"];

fn open() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    (dir, db)
}

fn raw_row(db: &Db, session: &str, stage: &str, paused: Option<&str>, updated_at: i64) {
    let (session, stage, paused) = (session.to_string(), stage.to_string(), paused.map(str::to_string));
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO kernel_state
               (session_id, size, stage, milestone, milestones, check_round, verify_round,
                budget_spent_usd, lease, paused, plan_path, last_checkpoint, seq, updated_at)
             VALUES (?1, 'small', ?2, 0, 0, 0, 0, 0.0, NULL, ?3, NULL, NULL, 1, ?4)",
            (session, stage, paused, updated_at),
        )?;
        Ok(())
    })
    .unwrap();
}

fn count(db: &Db, table: &'static str) -> i64 {
    db.read(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?)).unwrap()
}

fn state(session: &str) -> KernelState {
    KernelState {
        session: session.to_string(),
        size: Size::Large,
        stage: Stage::Check,
        milestone: 2,
        milestones: 4,
        check_round: 1,
        verify_round: 2,
        budget_spent_usd: 1.25,
        lease: Some("writer-1".into()),
        paused: Some(PauseReason::CheckFailed),
        plan_path: Some(".teff/plans/s1.md".into()),
        last_checkpoint: Some("abc123".into()),
        seq: 0,
    }
}

#[test]
fn save_then_load_returns_same_state() {
    let (_dir, db) = open();
    let saved = state("s1").save(&db).unwrap();
    let loaded = KernelState::load(&db, "s1").unwrap().expect("a row");
    assert_eq!(saved, loaded);
    assert_eq!((loaded.size, loaded.stage, loaded.milestone, loaded.milestones), (Size::Large, Stage::Check, 2, 4));
    assert_eq!((loaded.check_round, loaded.verify_round, loaded.budget_spent_usd), (1, 2, 1.25));
    assert_eq!(loaded.lease.as_deref(), Some("writer-1"));
    assert_eq!(loaded.paused, Some(PauseReason::CheckFailed));
    assert_eq!(loaded.plan_path.as_deref(), Some(".teff/plans/s1.md"));
    assert_eq!(loaded.last_checkpoint.as_deref(), Some("abc123"));
}

#[test]
fn save_increments_seq_each_time() {
    let (_dir, db) = open();
    let st = state("s1");
    let seqs: Vec<i64> = (0..3).map(|_| st.save(&db).unwrap().seq).collect();
    assert_eq!(seqs, [1, 2, 3]);
    assert_eq!(KernelState::load(&db, "s1").unwrap().unwrap().seq, 3);
}

#[test]
fn load_of_unknown_session_is_none() {
    let (_dir, db) = open();
    assert_eq!(KernelState::load(&db, "nobody").unwrap(), None);
}

#[test]
fn load_rejects_unknown_stage_text() {
    let (_dir, db) = open();
    raw_row(&db, "s1", "bogus", None, 1);
    let err = KernelState::load(&db, "s1").unwrap_err();
    assert!(err.contains("stage"), "{err}");
}

#[test]
fn new_large_starts_at_plan_and_small_at_work() {
    let large = KernelState::new("s", Size::Large);
    assert_eq!((large.stage, large.milestone, large.check_round, large.verify_round, large.seq), (Stage::Plan, 0, 0, 0, 0));
    assert_eq!((large.budget_spent_usd, large.lease, large.paused), (0.0, None, None));
    assert_eq!(KernelState::new("s", Size::Small).stage, Stage::Work);
    assert_eq!(KernelState::new("s", Size::Medium).stage, Stage::Work);
}

#[test]
fn begin_milestone_resets_rounds() {
    let mut st = KernelState::new("s", Size::Large);
    assert_eq!((st.next_check_round(), st.next_check_round(), st.next_verify_round()), (1, 2, 1));
    st.stage = Stage::Verify;
    st.begin_milestone(1);
    assert_eq!((st.milestone, st.check_round, st.verify_round, st.stage), (1, 0, 0, Stage::Work));
}

#[test]
fn lease_is_held_by_one_writer() {
    let mut st = KernelState::new("s", Size::Small);
    st.acquire_lease("a").unwrap();
    let err = st.acquire_lease("b").unwrap_err();
    assert!(err.contains("lease held by a"), "{err}");
    st.acquire_lease("a").unwrap();
    assert_eq!(st.lease.as_deref(), Some("a"));
}

#[test]
fn lease_release_then_acquire_by_other() {
    let mut st = KernelState::new("s", Size::Small);
    st.acquire_lease("a").unwrap();
    st.release_lease();
    assert_eq!(st.lease, None);
    st.acquire_lease("b").unwrap();
    assert_eq!(st.lease.as_deref(), Some("b"));
}

#[test]
fn pause_and_resume_roundtrip() {
    let (_dir, db) = open();
    let mut st = KernelState::new("s1", Size::Small);
    st.acquire_lease("a").unwrap();
    st.pause(PauseReason::Budget);
    st.save(&db).unwrap();
    let mut loaded = KernelState::load(&db, "s1").unwrap().unwrap();
    assert_eq!((loaded.paused, loaded.lease.clone()), (Some(PauseReason::Budget), None));
    loaded.resume().unwrap();
    assert_eq!(loaded.paused, None);
    assert_eq!(loaded.resume(), Err("not paused".to_string()));
}

#[test]
fn mark_paused_persists_and_missing_row_is_error() {
    let (_dir, db) = open();
    KernelState::new("s1", Size::Small).save(&db).unwrap();
    KernelState::mark_paused(&db, "s1", PauseReason::Failure).unwrap();
    assert_eq!(KernelState::load(&db, "s1").unwrap().unwrap().paused, Some(PauseReason::Failure));
    assert_eq!(KernelState::mark_paused(&db, "nobody", PauseReason::Failure).unwrap_err(), "no kernel state");
}

#[test]
fn latest_unfinished_picks_newest_not_done() {
    let (_dir, db) = open();
    raw_row(&db, "A", "work", None, 1);
    raw_row(&db, "B", "done", None, 2);
    raw_row(&db, "C", "check", Some("budget"), 3);
    assert_eq!(KernelState::latest_unfinished(&db).unwrap().unwrap().session, "C");
    db.write(|tx| {
        tx.execute("UPDATE kernel_state SET stage = 'done' WHERE session_id = 'C'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(KernelState::latest_unfinished(&db).unwrap().unwrap().session, "A");
}

#[test]
fn saving_state_leaves_message_log_untouched() {
    let (_dir, db) = open();
    let now = now_ms();
    let session = Session {
        id: "s1".into(),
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
    };
    let message = Message {
        id: "m1".into(),
        session_id: "s1".into(),
        turn: 1,
        seq: 1,
        role: "user".into(),
        content: Some("hello".into()),
        blocks: None,
        tokens: None,
        created_at: now,
    };
    db.write(move |tx| {
        rows::insert_session(tx, &session)?;
        rows::insert_message(tx, &message)
    })
    .unwrap();
    let before = ["messages", "tool_calls", "turn_facts"].map(|t| count(&db, t));
    assert_eq!(before[0], 1);
    let st = KernelState::new("s1", Size::Large);
    for _ in 0..3 {
        st.save(&db).unwrap();
    }
    assert_eq!(["messages", "tool_calls", "turn_facts"].map(|t| count(&db, t)), before);
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn log_tables_have_no_rewriting_statements_in_src() {
    const STATEMENTS: [&str; 6] = [
        "update messages",
        "update tool_calls",
        "update turn_facts",
        "delete from messages",
        "delete from tool_calls",
        "delete from turn_facts",
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).unwrap().map(Result::unwrap) {
        let src = entry.path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut hits = Vec::new();
    for file in files {
        let rel = file.strip_prefix(&crates).unwrap().to_string_lossy().replace('\\', "/");
        let text = fs::read_to_string(&file).unwrap();
        for (i, line) in text.lines().enumerate() {
            let lower = line.to_lowercase();
            if STATEMENTS.iter().any(|s| lower.contains(s)) {
                hits.push(format!("crates/{rel}:{}", i + 1));
            }
        }
    }
    let new: Vec<&String> = hits.iter().filter(|h| !ALLOWED.contains(&h.as_str())).collect();
    assert!(new.is_empty(), "statements that rewrite the log tables: {new:?}");
}
