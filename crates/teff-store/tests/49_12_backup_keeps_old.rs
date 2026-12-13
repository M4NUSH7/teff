//! The pre-migration copy is replaced only by a complete one.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use teff_store::Db;

const NEW_MIGRATION: &str = "0030_rename_batch.sql";

/// The SQL file names of the `PROJECT` list, in order.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

/// A database that holds data and has a migration pending. Returns its version.
fn build_old(path: &Path) -> usize {
    let files = project_files();
    let before: Vec<_> = files.iter().take_while(|file| *file != NEW_MIGRATION).collect();
    assert!(before.len() < files.len(), "the rename migration is registered");
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for file in &before {
        let sql = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations").join(file)).unwrap();
        conn.execute_batch(&sql).unwrap();
    }
    conn.pragma_update(None, "user_version", before.len() as i64).unwrap();
    before.len()
}

fn bak(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn bak_tmp(path: &Path) -> PathBuf {
    let mut name = bak(path).into_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

#[test]
fn failed_copy_keeps_the_old_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    std::fs::write(bak(&path), b"the previous good backup").unwrap();
    // A directory where the temporary copy goes makes the copy fail.
    std::fs::create_dir(bak_tmp(&path)).unwrap();
    drop(Db::open(&path).unwrap());
    assert_eq!(std::fs::read(bak(&path)).unwrap(), b"the previous good backup");
}

#[test]
fn successful_copy_replaces_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let before = build_old(&path);
    std::fs::write(bak(&path), b"a stale copy from an earlier upgrade").unwrap();
    std::fs::write(bak_tmp(&path), b"left over from an interrupted copy").unwrap();
    drop(Db::open(&path).unwrap());
    assert!(!bak_tmp(&path).exists(), "the temporary copy remains");
    let c = Connection::open(bak(&path)).unwrap();
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, before as i64);
}
