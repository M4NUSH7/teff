//! Migration 0019: the `batch_jobs` and `batch_items` tables.

use teff_store::Db;

fn tables(db: &Db) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'batch_%' ORDER BY name")?;
        let names = stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(names)
    })
    .unwrap()
}

fn insert_job(db: &Db, id: &str, mode: &str, state: &str) -> teff_store::Result<()> {
    let (id, mode, state) = (id.to_string(), mode.to_string(), state.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO batch_jobs (id, created_ms, mode, provider, model, state, total, source)
             VALUES (?1, 1, ?2, 'p', 'm', ?3, 2, 'tasks.txt')",
            (id, mode, state),
        )?;
        Ok(())
    })
}

fn insert_item(db: &Db, job: &str, idx: i64, status: &str) -> teff_store::Result<()> {
    let (job, status) = (job.to_string(), status.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO batch_items (job_id, idx, custom_id, title, prompt_sha, status) VALUES (?1, ?2, 't0', 'title', 'sha', ?3)",
            (job, idx, status),
        )?;
        Ok(())
    })
}

fn count(db: &Db, table: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM {table}");
    db.read(move |c| Ok(c.query_row(&sql, [], |r| r.get(0))?)).unwrap()
}

#[test]
fn a_fresh_database_has_both_tables_at_the_last_version() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    assert_eq!(tables(&db), vec!["batch_items".to_string(), "batch_jobs".to_string()]);
}

#[test]
fn the_checks_reject_a_bad_mode_state_and_item_status() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    assert!(insert_job(&db, "bad-mode", "hybrid", "running").is_err());
    assert!(insert_job(&db, "bad-state", "remote", "paused").is_err());
    assert_eq!(count(&db, "batch_jobs"), 0);
    insert_job(&db, "good", "sequential", "running").unwrap();
    for state in ["submitted", "running", "ended", "failed", "cancelled", "expired"] {
        insert_job(&db, state, "remote", state).unwrap();
    }
    assert!(insert_item(&db, "good", 0, "done").is_err());
    for (idx, status) in ["pending", "ok", "error", "cancelled"].into_iter().enumerate() {
        insert_item(&db, "good", idx as i64, status).unwrap();
    }
    assert_eq!(count(&db, "batch_items"), 4);
    assert!(insert_item(&db, "missing", 0, "pending").is_err(), "an item needs its job");
}

#[test]
fn deleting_a_job_deletes_its_items() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    insert_job(&db, "one", "remote", "running").unwrap();
    insert_job(&db, "two", "remote", "running").unwrap();
    for idx in 0..3 {
        insert_item(&db, "one", idx, "pending").unwrap();
    }
    insert_item(&db, "two", 0, "pending").unwrap();
    db.write(|tx| {
        tx.execute("DELETE FROM batch_jobs WHERE id = 'one'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(count(&db, "batch_items"), 1);
}
