//! `insert_unique`, trust that is only raised, `/memory remember` and the `remember that` prompt (47-16).

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use commands_common::{Env, command, errors, findings, finish, start};
use support::{open_db, session};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::dedupe::InsertOutcome;
use teff_core::memory::{DecisionLog, Filter, Memory, MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::protocol::SessionId;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_store::Db;

fn rig() -> (tempfile::TempDir, Arc<Db>, MemoryStore) {
    let (tmp, db) = open_db();
    let store = MemoryStore::new(db.clone());
    (tmp, db, store)
}

fn fact(text: &str, trust: Trust, why: Option<&str>) -> NewMemory {
    let mut n = NewMemory::new(text, MemoryType::Fact);
    n.trust = trust;
    n.why = why.map(str::to_string);
    n
}

fn created(outcome: InsertOutcome) -> String {
    match outcome {
        InsertOutcome::Created(id) => id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn all(store: &MemoryStore) -> Vec<Memory> {
    store.list(&Filter::default()).unwrap()
}

#[test]
fn new_content_is_created() {
    let (_tmp, _db, store) = rig();
    let id = created(store.insert_unique(fact("Use SQLite", Trust::Model, None)).unwrap());
    assert_eq!(store.get(&id).unwrap().unwrap().content, "Use SQLite");
}

#[test]
fn same_text_with_other_case_and_spacing_is_a_duplicate() {
    let (_tmp, _db, store) = rig();
    let id = created(store.insert_unique(fact("Use  SQLite", Trust::Model, None)).unwrap());
    let again = store.insert_unique(fact("use sqlite", Trust::Model, None)).unwrap();
    assert_eq!(again, InsertOutcome::Duplicate { existing: id, upgraded: false });
    assert_eq!(all(&store).len(), 1);
}

#[test]
fn higher_trust_upgrades_the_existing_row() {
    let (_tmp, _db, store) = rig();
    let id = created(store.insert_unique(fact("Use SQLite", Trust::Model, None)).unwrap());
    let again = store.insert_unique(fact("use sqlite", Trust::User, None)).unwrap();
    assert_eq!(again, InsertOutcome::Duplicate { existing: id.clone(), upgraded: true });
    assert_eq!(store.get(&id).unwrap().unwrap().trust, Trust::User);
}

#[test]
fn lower_or_equal_trust_changes_nothing() {
    let (_tmp, _db, store) = rig();
    let id = created(store.insert_unique(fact("Use SQLite", Trust::User, None)).unwrap());
    for trust in [Trust::Model, Trust::User] {
        let again = store.insert_unique(fact("use sqlite", trust, None)).unwrap();
        assert_eq!(again, InsertOutcome::Duplicate { existing: id.clone(), upgraded: false });
        assert_eq!(store.get(&id).unwrap().unwrap().trust, Trust::User);
    }
}

#[test]
fn a_duplicate_with_a_why_fills_a_missing_why() {
    let (_tmp, _db, store) = rig();
    let id = created(store.insert_unique(fact("Use SQLite", Trust::Model, None)).unwrap());
    store.insert_unique(fact("use sqlite", Trust::Model, Some("one file, no server"))).unwrap();
    assert_eq!(store.get(&id).unwrap().unwrap().why.as_deref(), Some("one file, no server"));
    store.insert_unique(fact("USE SQLITE", Trust::Model, Some("another reason"))).unwrap();
    assert_eq!(store.get(&id).unwrap().unwrap().why.as_deref(), Some("one file, no server"), "an existing why is kept");
}

#[test]
fn deleted_rows_do_not_count() {
    let (_tmp, _db, store) = rig();
    let old = created(store.insert_unique(fact("Use SQLite", Trust::Model, None)).unwrap());
    store.delete(&old, false).unwrap();
    let new = created(store.insert_unique(fact("use sqlite", Trust::Model, None)).unwrap());
    assert_ne!(old, new);
}

#[test]
fn old_rows_without_a_hash_are_hashed_first() {
    let (_tmp, db, store) = rig();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO memories (id, content, type, sources, created_at, updated_at) VALUES ('m-old', 'an old fact', 'fact', '[]', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let again = store.insert_unique(fact("An  OLD fact", Trust::Model, None)).unwrap();
    assert_eq!(again, InsertOutcome::Duplicate { existing: "m-old".into(), upgraded: false });
    assert!(store.get("m-old").unwrap().unwrap().norm_sha.is_some(), "the old row was hashed");
}

async fn session_for(env: &Env) -> (teff_core::protocol::FrontEnd, teff_core::session::SessionHandle) {
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    (front, handle)
}

fn memories(env: &Env) -> Vec<Memory> {
    all(&MemoryStore::new(Arc::new(env.db())))
}

#[tokio::test]
async fn remember_command_stores_a_user_fact_and_replies_with_the_display_id() {
    let env = Env::new();
    let (mut front, handle) = session_for(&env).await;
    let said = findings(&command(&mut front, "memory", "remember  Use SQLite for state ").await);
    assert!(said.first().is_some_and(|l| l.starts_with("remembered mem:")), "{said:?}");
    finish(front, handle).await;
    let rows = memories(&env);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].trust), (MemoryType::Fact, Trust::User));
    assert_eq!(rows[0].content, "Use SQLite for state");
    assert_eq!(rows[0].sources, ["user"]);
}

#[tokio::test]
async fn remember_command_refuses_over_200_characters() {
    let env = Env::new();
    let (mut front, handle) = session_for(&env).await;
    let events = command(&mut front, "memory", &format!("remember {}", "x".repeat(201))).await;
    assert_eq!(errors(&events), ["a memory is at most 200 characters; this one has 201"]);
    finish(front, handle).await;
    assert!(memories(&env).is_empty());
}

async fn prompt(db: &Arc<Db>, text: &str) {
    let log = DecisionLog::new(db.clone());
    log.run(&HookEvent::UserPrompt { session: SessionId("s1".into()), turn: 1, prompt: text.into() }).await;
    db.flush().unwrap();
}

fn decision_ids(db: &Db) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare("SELECT id FROM decisions")?;
        Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn a_remember_prompt_stores_a_user_fact_and_still_records_the_decision() {
    let (_tmp, db, store) = rig();
    session(&db, "s1", None, "orchestrator");
    prompt(&db, "  Remember that we use tabs in Go files").await;
    let ids = decision_ids(&db);
    assert_eq!(ids.len(), 1, "the decision is still recorded");
    let rows = all(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].kind, rows[0].trust), (MemoryType::Fact, Trust::User));
    assert_eq!(rows[0].content, "we use tabs in Go files");
    assert_eq!(rows[0].sources, [format!("dec:{}", ids[0])]);
}

#[tokio::test]
async fn other_prompts_store_nothing() {
    let (_tmp, db, store) = rig();
    session(&db, "s1", None, "orchestrator");
    prompt(&db, "please remember to run tests").await;
    assert_eq!(decision_ids(&db).len(), 1);
    assert!(all(&store).is_empty());
}
