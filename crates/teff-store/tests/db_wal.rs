//! The write-ahead log stays bounded: checkpointed without waiting after a large write, truncated when the database closes.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use teff_store::Db;
use teff_store::db::WAL_SIZE_LIMIT;

/// A connection that has read the file, so it stays attached to the log until dropped.
fn attached(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).unwrap();
    conn
}

fn wal_len(db: &Path) -> u64 {
    let mut name = db.as_os_str().to_owned();
    name.push("-wal");
    std::fs::metadata(PathBuf::from(name)).map_or(0, |m| m.len())
}

/// One transaction of about `WAL_SIZE_LIMIT` plus 8 MiB.
fn large_write(db: &Db) {
    let megabytes = WAL_SIZE_LIMIT / (1024 * 1024) + 8;
    db.write(move |tx| {
        tx.execute_batch("CREATE TABLE bulk (b BLOB)")?;
        for _ in 0..megabytes {
            tx.execute("INSERT INTO bulk (b) VALUES (randomblob(1048576))", [])?;
        }
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
}

#[test]
fn a_large_write_leaves_a_log_within_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let db = Db::open(&path).unwrap();
    let other = attached(&path);
    large_write(&db);
    // The checkpoint after the large write does not wait; the next write restarts the log within the limit.
    db.write(|tx| Ok(tx.execute_batch("INSERT INTO bulk (b) VALUES (x'00')")?)).unwrap();
    db.flush().unwrap();
    assert!(wal_len(&path) <= WAL_SIZE_LIMIT, "log is {} bytes while open", wal_len(&path));
    drop(other);
}

#[test]
fn a_large_write_never_waits_for_a_reader_that_holds_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let db = Db::open(&path).unwrap();
    db.write(|tx| Ok(tx.execute_batch("CREATE TABLE small (n INTEGER); INSERT INTO small VALUES (1)")?)).unwrap();
    // A reader inside a read transaction pins the log: a truncating checkpoint would wait for it.
    let reader = attached(&path);
    reader.execute_batch("BEGIN").unwrap();
    reader.query_row("SELECT count(*) FROM small", [], |r| r.get::<_, i64>(0)).unwrap();
    let started = std::time::Instant::now();
    large_write(&db);
    db.write(|tx| Ok(tx.execute_batch("INSERT INTO bulk (b) VALUES (x'00')")?)).unwrap();
    db.flush().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "writes waited {:?} on a reader", started.elapsed());
    reader.execute_batch("COMMIT").unwrap();
    drop(reader);
}

#[test]
fn closing_the_database_empties_the_log_even_with_another_connection_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let db = Db::open(&path).unwrap();
    let other = attached(&path);
    db.write(|tx| {
        tx.execute_batch("CREATE TABLE small (n INTEGER); INSERT INTO small VALUES (1)")?;
        Ok(())
    })
    .unwrap();
    assert!(wal_len(&path) > 0, "the small write is in the log");
    drop(db);
    assert_eq!(wal_len(&path), 0, "close folds the log into the database");
    drop(other);
}

#[test]
fn the_size_limit_pragma_is_set_on_every_connection() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    let limit: i64 = db.read(|c| Ok(c.query_row("PRAGMA journal_size_limit", [], |r| r.get(0))?)).unwrap();
    assert_eq!(limit, WAL_SIZE_LIMIT as i64);
}
