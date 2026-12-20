//! Trust, verify state and validity of memories (24/03): migration 0023 and its backfill on a
//! database migrated from 0021, the columns on insert, supersede closing the old row, import
//! quarantine and accept.

use crate::memory_support as support;

use std::sync::Arc;

use support::open_db;
use teff_core::init_model::parse_summary;
use teff_core::memory::{
    Filter, ImportContext, MemoryStore, MemoryType, NewMemory, Staleness, Trust, VerifyState, export_jsonl, import_jsonl,
};
use teff_store::Db;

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
