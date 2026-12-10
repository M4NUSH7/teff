//! Trust, verify state and validity of memories (24/03): migration 0023 and its backfill on a
//! database migrated from 0021, the columns on insert, supersede closing the old row, import
//! quarantine and accept.

use crate::memory_support as support;

use std::path::Path;
use std::sync::Arc;

use support::open_db;
use teff_core::init_model::parse_summary;
use teff_core::memory::{
    Filter, ImportContext, MemoryStore, MemoryType, NewMemory, Staleness, Trust, VerifyState, export_jsonl, import_jsonl,
};
use teff_store::Db;

// The first 21 entries of the project list (up to 0021), in list order.
const V21: [&str; 21] = [
    include_str!("../../../teff-store/src/migrations/0001_core.sql"),
    include_str!("../../../teff-store/src/migrations/0002_code_index.sql"),
    include_str!("../../../teff-store/src/migrations/0003_turns.sql"),
    include_str!("../../../teff-store/src/migrations/0004_sot.sql"),
    include_str!("../../../teff-store/src/migrations/0010_mcp.sql"),
    include_str!("../../../teff-store/src/migrations/0012_cache_miss.sql"),
    include_str!("../../../teff-store/src/migrations/0005_gate.sql"),
    include_str!("../../../teff-store/src/migrations/0008_memory.sql"),
    include_str!("../../../teff-store/src/migrations/0011_context.sql"),
    include_str!("../../../teff-store/src/migrations/0006_routing.sql"),
    include_str!("../../../teff-store/src/migrations/0013_usage_detail.sql"),
    include_str!("../../../teff-store/src/migrations/0007_subagents.sql"),
    include_str!("../../../teff-store/src/migrations/0014_orchestrators.sql"),
    include_str!("../../../teff-store/src/migrations/0009_skills.sql"),
    include_str!("../../../teff-store/src/migrations/0015_judge.sql"),
    include_str!("../../../teff-store/src/migrations/0016_overrides.sql"),
    include_str!("../../../teff-store/src/migrations/0017_agent_messages.sql"),
    include_str!("../../../teff-store/src/migrations/0018_turn_state.sql"),
    include_str!("../../../teff-store/src/migrations/0019_batches.sql"),
    include_str!("../../../teff-store/src/migrations/0020_lineage.sql"),
    include_str!("../../../teff-store/src/migrations/0021_turn_state_harness.sql"),
];

fn version_21(path: &Path) {
    let c = rusqlite::Connection::open(path).unwrap();
    for sql in V21 {
        c.execute_batch(sql).unwrap();
    }
    c.pragma_update(None, "user_version", 21).unwrap();
}

fn raw_row(c: &rusqlite::Connection, id: &str, sources: &str, origin: Option<&str>, created_at: i64) {
    c.execute(
        "INSERT INTO memories (id, content, type, sources, origin, created_at, updated_at)
         VALUES (?1, ?2, 'fact', ?3, ?4, ?5, ?5)",
        rusqlite::params![id, format!("content of {id}"), sources, origin, created_at],
    )
    .unwrap();
}

fn store() -> (tempfile::TempDir, Arc<Db>, MemoryStore) {
    let (tmp, db) = open_db();
    let store = MemoryStore::new(db.clone());
    (tmp, db, store)
}

fn no_context() -> ImportContext {
    ImportContext {
        is_active: Box::new(|_| true),
        symbol_exists: Box::new(|_| true),
    }
}

// Behaviour 1: the four columns, their defaults and their checks.
#[test]
fn migration_0023_adds_the_columns_with_defaults_and_checks() {
    let (_tmp, db, store) = store();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO memories (id, content, type, created_at, updated_at) VALUES ('plain', 'x', 'fact', 5, 5)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let m = store.get("plain").unwrap().unwrap();
    assert_eq!((m.trust, m.verify), (Trust::Model, VerifyState::Unchecked));
    assert_eq!(m.valid_to, None);
    for sql in [
        "UPDATE memories SET trust = 'robot' WHERE id = 'plain'",
        "UPDATE memories SET verify = 'maybe' WHERE id = 'plain'",
    ] {
        assert!(db.write(move |tx| Ok(tx.execute(sql, [])?)).is_err(), "{sql} must be refused");
    }
    for t in [Trust::User, Trust::Harness, Trust::Model, Trust::Imported] {
        let sql = format!("UPDATE memories SET trust = '{}' WHERE id = 'plain'", t.as_str());
        db.write(move |tx| Ok(tx.execute(&sql, [])?)).unwrap();
        assert_eq!(store.get("plain").unwrap().unwrap().trust, t);
    }
    for v in [VerifyState::Verified, VerifyState::Unverified, VerifyState::Stale, VerifyState::Unchecked] {
        let sql = format!("UPDATE memories SET verify = '{}' WHERE id = 'plain'", v.as_str());
        db.write(move |tx| Ok(tx.execute(&sql, [])?)).unwrap();
        assert_eq!(store.get("plain").unwrap().unwrap().verify, v);
    }
}

// Behaviour 2: the backfill on a database that was at 0021.
#[test]
fn backfill_sets_trust_verify_and_valid_from_on_rows_that_existed_at_0021() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    version_21(&path);
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        raw_row(&c, "init-row", r#"["init"]"#, Some("init"), 1_000);
        raw_row(&c, "edit-row", "[]", None, 2_000);
        raw_row(&c, "compiled-row", r#"["dec1","s1:2"]"#, None, 3_000);
        raw_row(&c, "moved-row", "[]", Some("alpha"), 4_000);
    }
    let db = Arc::new(Db::open(&path).unwrap());
    let store = MemoryStore::new(db.clone());
    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    assert!(version >= 23, "the database migrated past 0021");

    let get = |id: &str| store.get(id).unwrap().unwrap();
    let init = get("init-row");
    assert_eq!((init.trust, init.verify), (Trust::Model, VerifyState::Unchecked));
    let edit = get("edit-row");
    assert_eq!((edit.trust, edit.verify), (Trust::User, VerifyState::Unchecked));
    let compiled = get("compiled-row");
    assert_eq!((compiled.trust, compiled.verify), (Trust::Model, VerifyState::Unchecked));
    assert_eq!(get("moved-row").trust, Trust::Imported, "origin is another project");
    for (id, created) in [("init-row", 1_000), ("edit-row", 2_000), ("compiled-row", 3_000), ("moved-row", 4_000)] {
        let m = get(id);
        assert_eq!((m.valid_from, m.valid_to), (created, None), "{id}");
    }
    let stored: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM memories WHERE valid_from IS NULL", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(stored, 0, "valid_from is stored, not derived on read");
}

// Behaviour 1 and 2 on write: insert sets the columns; init memories are the model's.
#[test]
fn insert_sets_trust_verify_and_valid_from() {
    let (_tmp, _db, store) = store();
    let plain = store.insert(&NewMemory::new("a plain memory", MemoryType::Fact)).unwrap();
    assert_eq!((plain.trust, plain.verify), (Trust::Model, VerifyState::Unchecked));
    assert_eq!((plain.valid_from, plain.valid_to), (plain.created_at, None));

    let mut n = NewMemory::new("a user memory", MemoryType::Preference);
    n.trust = Trust::User;
    n.verify = VerifyState::Verified;
    n.created_at = Some(123_456);
    let user = store.insert(&n).unwrap();
    assert_eq!((user.trust, user.verify), (Trust::User, VerifyState::Verified));
    assert_eq!((user.created_at, user.valid_from), (123_456, 123_456));

    let init = parse_summary(r#"[{"content":"A Rust workspace","kind":"fact"}]"#).unwrap();
    assert_eq!((init[0].trust, init[0].verify), (Trust::Model, VerifyState::Unchecked));
}

// Behaviour 4: a supersede closes the old row; nothing is deleted.
#[test]
fn supersede_closes_the_old_row_with_the_new_rows_valid_from_and_marks_it_stale() {
    let (_tmp, _db, store) = store();
    let mut old_n = NewMemory::new("the build uses make", MemoryType::Fact);
    old_n.created_at = Some(1_000);
    let old = store.insert(&old_n).unwrap();
    assert_eq!((old.valid_to, old.staleness), (None, Staleness::Fresh));

    let mut new_n = NewMemory::new("the build uses cargo", MemoryType::Fact);
    new_n.supersedes = Some(old.id.clone());
    let new = store.insert(&new_n).unwrap();

    let closed = store.get(&old.id).unwrap().expect("the old row is kept");
    assert_eq!(closed.valid_to, Some(new.valid_from));
    assert_eq!(closed.staleness, Staleness::Stale);
    assert_eq!(closed.valid_from, 1_000, "the old row's start does not move");
    assert_eq!(closed.deleted_at, None);
    assert_eq!((new.valid_to, new.staleness), (None, Staleness::Fresh));
    assert_eq!(new.supersedes.as_deref(), Some(old.id.as_str()));
    assert_eq!(store.list(&Filter { include_deleted: true, ..Default::default() }).unwrap().len(), 2);
}

// Behaviour 4 for a contradicted row the compiler marks stale without a `supersedes` pointer.
#[test]
fn going_stale_closes_validity_once_and_a_supersede_close_is_kept() {
    let (_tmp, _db, store) = store();
    let a = store.insert(&NewMemory::new("fact a", MemoryType::Fact)).unwrap();
    store.set_staleness(&a.id, Staleness::Stale).unwrap();
    let closed = store.get(&a.id).unwrap().unwrap();
    assert!(closed.valid_to.is_some_and(|t| t >= closed.valid_from));
    let first = closed.valid_to;
    store.set_staleness(&a.id, Staleness::Stale).unwrap();
    assert_eq!(store.get(&a.id).unwrap().unwrap().valid_to, first, "the first close stands");

    let b = store.insert(&NewMemory::new("fact b", MemoryType::Fact)).unwrap();
    store.set_staleness(&b.id, Staleness::Archived).unwrap();
    assert_eq!(store.get(&b.id).unwrap().unwrap().valid_to, None, "archiving is not a supersede");
}

// Behaviour 3: import writes `imported`; accept sets `user`.
#[test]
fn import_quarantines_rows_as_imported_and_accept_sets_user() {
    let (_tmp_a, _db_a, a) = store();
    for text in ["rule one", "rule two", "rule three"] {
        let mut n = NewMemory::new(text, MemoryType::Convention);
        n.trust = Trust::User;
        a.insert(&n).unwrap();
    }
    let export = export_jsonl(&a, "alpha").unwrap();

    let (_tmp_b, _db_b, b) = store();
    let report = import_jsonl(&b, &export, &no_context()).unwrap();
    assert_eq!(report.added, 3);
    let all = b.list(&Filter::default()).unwrap();
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|m| m.trust == Trust::Imported && m.origin.as_deref() == Some("alpha")));

    let one = &all[0];
    assert!(b.accept(&one.id).unwrap());
    let accepted = b.get(&one.id).unwrap().unwrap();
    assert_eq!(accepted.trust, Trust::User);
    assert!(!b.accept(&one.id).unwrap(), "a second accept changes nothing");
    let still: Vec<_> = b.list(&Filter::default()).unwrap().into_iter().filter(|m| m.trust == Trust::Imported).collect();
    assert_eq!(still.len(), 2);
    assert!(b.accept("no-such-id").is_err());
}

// Another project's origin marks a row imported, from a database at 0021 and from one at 0008.
#[test]
fn backfill_marks_rows_another_project_exported_as_imported() {
    for version in [8, 21] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("teff.db");
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            for sql in &V21[..version] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", version as i64).unwrap();
            raw_row(&c, "foreign", "[]", Some("alpha"), 1_000);
            raw_row(&c, "foreign-src", r#"["dec1"]"#, Some("beta"), 2_000);
            raw_row(&c, "empty-origin", "[]", Some(""), 3_000);
            raw_row(&c, "own-edit", "[]", None, 4_000);
            raw_row(&c, "own-compiled", r#"["dec1"]"#, None, 5_000);
        }
        let store = MemoryStore::new(Arc::new(Db::open(&path).unwrap()));
        let trust = |id: &str| store.get(id).unwrap().unwrap().trust;
        assert_eq!(trust("foreign"), Trust::Imported, "from {version}");
        assert_eq!(trust("foreign-src"), Trust::Imported, "from {version}");
        assert_eq!(trust("empty-origin"), Trust::Model, "from {version}");
        assert_eq!(trust("own-edit"), Trust::User, "from {version}");
        assert_eq!(trust("own-compiled"), Trust::Model, "from {version}");
    }
}
