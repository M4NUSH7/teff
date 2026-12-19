//! An export is a copy as it is: never migrated, no backup made, and one already in the export folder is left alone.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::stderr;
use rusqlite::Connection;
use teff_store::{Library, ProjectRef, TeffHome};

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations")
}

/// The SQL file names of the `PROJECT` list in `mod.rs`, in list order (version = position).
fn project_migration_files() -> Vec<String> {
    let source = fs::read_to_string(migrations_dir().join("mod.rs")).expect("read migrations/mod.rs");
    let block = source.split("const PROJECT").nth(1).and_then(|s| s.split("];").next()).expect("PROJECT list");
    block
        .lines()
        .filter_map(|line| line.split("include_str!(\"").nth(1))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_string)
        .collect()
}

/// A store with the given migration files applied in order and `user_version` set.
fn database_at(path: &Path, files: &[String]) -> Connection {
    let conn = Connection::open(path).expect("create the store");
    for file in files {
        let sql = fs::read_to_string(migrations_dir().join(file)).expect("read migration");
        conn.execute_batch(&sql).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    conn.pragma_update(None, "user_version", files.len() as i64).expect("set user_version");
    conn
}

#[test]
fn reexport_keeps_an_existing_backup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(tmp.path());
    home.ensure().expect("ensure home");
    let library = Library::open(&home).expect("open the library");
    let root = tmp.path().join("user").join("legacy");
    fs::create_dir_all(root.join(".git")).expect("mkdir .git");
    library
        .touch(&ProjectRef { id: "11111111".into(), name: "legacy".into(), root: root.clone(), is_git: true })
        .expect("register the project");

    // One migration behind: a migrating export would raise its version.
    let all = project_migration_files();
    let (_, before) = all.split_last().expect("migration list");
    let state = root.join(".teff").join("state");
    fs::create_dir_all(&state).expect("mkdir state");
    database_at(&teff_store::memory_db(&state), before)
        .execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','worker','manual','efficient',1000,1000)", [])
        .expect("seed a session");

    let out = tmp.path().join("export");
    let export = || -> PathBuf {
        let run = common::run_teff(&["projects", "export", "legacy", "--out", &out.to_string_lossy()], tmp.path(), &[]);
        assert!(run.status.success(), "export failed: {}", stderr(&run));
        fs::read_dir(&out).expect("read the export folder").flatten().next().expect("one exported folder").path()
    };

    let target = export();
    let backup = target.join("memory.teffdb.bak");
    assert!(!backup.exists(), "a first export leaves no backup");
    let known = b"an earlier backup".to_vec();
    fs::write(&backup, &known).expect("write the old backup");

    assert_eq!(export(), target);
    assert_eq!(fs::read(&backup).expect("read the backup"), known);
    assert!(!target.join("memory.teffdb.bak.keep").exists(), "no renamed copy is left");
    let conn = Connection::open(teff_store::memory_db(&target)).expect("open the export");
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).expect("user_version");
    assert_eq!(version, before.len() as i64, "the export is not migrated");
}
