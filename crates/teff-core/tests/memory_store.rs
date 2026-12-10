//! The memory tables and `MemoryStore`: the 200-character checks, FTS, filters, merge, delete,
//! agent memory, compile marks, and survival across a restart.

#[path = "memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::memory::{
    Filter, HitKind, LinkKind, MemoryError, MemoryStore, MemoryType, NewMemory, RunMark, RunRecord, Staleness,
};
use teff_core::protocol::Role;
use teff_store::Db;

fn store() -> (tempfile::TempDir, Arc<Db>, MemoryStore) {
    let (tmp, db) = open_db();
    let store = MemoryStore::new(db.clone());
    (tmp, db, store)
}

fn add(store: &MemoryStore, content: &str, kind: MemoryType, tags: &[&str]) -> String {
    let mut n = NewMemory::new(content, kind);
    n.sot_tags = tags.iter().map(|t| t.to_string()).collect();
    store.insert(&n).unwrap().id
}

#[test]
fn the_database_rejects_content_over_200_characters_and_keeps_200() {
    let (_tmp, db, _store) = store();
    let insert = |content: String, table: &'static str| {
        db.write(move |tx| {
            let sql = if table == "memories" {
                "INSERT INTO memories (id, content, type, created_at, updated_at) VALUES (?1, ?2, 'fact', 0, 0)"
            } else {
                "INSERT INTO agent_memory (id, role, content, type, created_at, updated_at) VALUES (?1, 'worker', ?2, 'fact', 0, 0)"
            };
            tx.execute(sql, (new_id(), content))?;
            Ok(())
        })
    };
    fn new_id() -> String {
        teff_store::new_id()
    }
    for table in ["memories", "agent_memory"] {
        assert!(insert("x".repeat(200), table).is_ok(), "{table}");
        assert!(insert("x".repeat(201), table).is_err(), "{table}");
    }
}

#[test]
fn decisions_gain_sot_tags_defaulting_to_an_empty_list() {
    let (_tmp, db, _store) = store();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "hello", &[], 1);
    let tags: String = db
        .read(|c| Ok(c.query_row("SELECT sot_tags FROM decisions WHERE id = 'd1'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(tags, "[]");
}

#[test]
fn the_store_refuses_over_long_or_empty_content() {
    let (_tmp, _db, store) = store();
    assert!(store.insert(&NewMemory::new(&"y".repeat(201), MemoryType::Fact)).is_err());
    assert!(store.insert(&NewMemory::new("   ", MemoryType::Fact)).is_err());
    let id = add(&store, "short", MemoryType::Fact, &[]);
    assert!(store.rename(&id, &"z".repeat(201)).is_err());
    assert_eq!(store.get(&id).unwrap().unwrap().content, "short");
}

#[test]
fn fts_finds_an_inserted_memory_and_follows_a_rename_and_a_purge() {
    let (_tmp, _db, store) = store();
    let id = add(&store, "use tabs in Go files", MemoryType::Convention, &[]);
    let hits = store.search("tabs", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].kind, hits[0].id.as_str()), (HitKind::Memory, id.as_str()));
    store.rename(&id, "spaces everywhere").unwrap();
    assert!(store.search("tabs", 10).unwrap().is_empty());
    assert_eq!(store.search("spaces", 10).unwrap().len(), 1);
    store.delete(&id, true).unwrap();
    assert!(store.search("spaces", 10).unwrap().is_empty());
    assert!(store.get(&id).unwrap().is_none());
}

#[test]
fn list_filters_by_type_tag_staleness_and_deletion() {
    let (_tmp, _db, store) = store();
    let a = add(&store, "alpha convention", MemoryType::Convention, &["GO"]);
    let b = add(&store, "beta preference", MemoryType::Preference, &["GO", "UI"]);
    let c = add(&store, "gamma fact", MemoryType::Fact, &[]);
    store.set_staleness(&c, Staleness::Stale).unwrap();
    let ids = |f: Filter| -> Vec<String> { store.list(&f).unwrap().into_iter().map(|m| m.id).collect() };
    assert_eq!(ids(Filter::default()), [c.clone(), b.clone(), a.clone()]);
    assert_eq!(ids(Filter { kind: Some(MemoryType::Convention), ..Default::default() }), std::slice::from_ref(&a));
    assert_eq!(ids(Filter { tag: Some("UI".into()), ..Default::default() }), std::slice::from_ref(&b));
    assert_eq!(ids(Filter { staleness: Some(Staleness::Stale), ..Default::default() }), std::slice::from_ref(&c));
    store.delete(&a, false).unwrap();
    assert_eq!(ids(Filter::default()), [c.clone(), b.clone()]);
    assert_eq!(ids(Filter { include_deleted: true, ..Default::default() }).len(), 3);
    assert!(store.get(&a).unwrap().unwrap().deleted_at.is_some());
}

#[test]
fn candidates_are_fresh_undeleted_and_best_match_first() {
    let (_tmp, _db, store) = store();
    let weak = add(&store, "formatting matters sometimes", MemoryType::Fact, &[]);
    let strong = add(&store, "Go formatting uses tabs, tabs only: run gofmt formatting", MemoryType::Convention, &[]);
    let stale = add(&store, "tabs formatting gofmt old rule", MemoryType::Convention, &[]);
    let gone = add(&store, "tabs formatting gofmt deleted rule", MemoryType::Convention, &[]);
    store.set_staleness(&stale, Staleness::Stale).unwrap();
    store.delete(&gone, false).unwrap();
    let got: Vec<String> = store
        .candidates("how should Go formatting and tabs work with gofmt", 10)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(got, [strong, weak]);
    assert!(store.candidates("the and of", 10).unwrap().is_empty());
}

#[test]
fn search_covers_memories_and_decisions_and_the_sot_prefix_filters_by_tag() {
    let (_tmp, db, store) = store();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "please add pagination to the invoice list", &["BILLING"], 1);
    decision(&db, "d2", "s1", 2, "pagination for the user list", &["UI"], 2);
    let m = add(&store, "pagination is cursor based", MemoryType::Decision, &["BILLING"]);
    let hits = store.search("pagination", 10).unwrap();
    assert_eq!(hits.len(), 3);
    assert!(hits.iter().any(|h| h.kind == HitKind::Decision && h.id == "d2"));
    let billing: Vec<(HitKind, String)> =
        store.search("sot:BILLING pagination", 10).unwrap().into_iter().map(|h| (h.kind, h.id)).collect();
    assert_eq!(billing.len(), 2);
    assert!(billing.contains(&(HitKind::Memory, m)) && billing.contains(&(HitKind::Decision, "d1".into())));
    // Only a tag: the newest items carrying it.
    let tagged = store.search("sot:UI", 10).unwrap();
    assert_eq!(tagged.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["d2"]);
    assert!(store.search("", 10).unwrap().is_empty());
    assert_eq!(store.search("pagination", 1).unwrap().len(), 1);
}

#[test]
fn a_repeated_sot_key_counts_once() {
    let (_tmp, db, store) = store();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "add pagination", &["UI"], 1);
    let ids: Vec<String> = store.search("sot:UI sot:UI pagination", 10).unwrap().into_iter().map(|h| h.id).collect();
    assert_eq!(ids, ["d1"]);
}

#[test]
fn merge_unions_provenance_keeps_the_larger_confidence_links_and_archives() {
    let (_tmp, _db, store) = store();
    let mut a = NewMemory::new("use tabs", MemoryType::Convention);
    a.sources = vec!["d1".into()];
    a.confidence = 0.6;
    let mut b = NewMemory::new("tabs always", MemoryType::Convention);
    b.sources = vec!["d1".into(), "d2".into()];
    b.confidence = 0.9;
    let (a, b) = (store.insert(&a).unwrap().id, store.insert(&b).unwrap().id);
    store.merge(&a, &b).unwrap();
    let kept = store.get(&a).unwrap().unwrap();
    assert_eq!(kept.sources, ["d1", "d2"]);
    assert!((kept.confidence - 0.9).abs() < 1e-6);
    assert_eq!(store.get(&b).unwrap().unwrap().staleness, Staleness::Archived);
    let links = store.links(&a).unwrap();
    assert_eq!((links[0].source.as_str(), links[0].target.as_str(), links[0].kind), (a.as_str(), b.as_str(), LinkKind::Merged));
    assert!(store.merge(&a, &a).is_err());
    assert!(matches!(store.merge(&a, "nope"), Err(MemoryError::Store(_))));
}

#[test]
fn delete_hides_or_purges_and_a_purge_unlinks_what_it_superseded() {
    let (_tmp, _db, store) = store();
    let old = add(&store, "old rule", MemoryType::Fact, &[]);
    let mut n = NewMemory::new("new rule", MemoryType::Fact);
    n.supersedes = Some(old.clone());
    let new = store.insert(&n).unwrap().id;
    store.link(&new, &old, LinkKind::Supersedes).unwrap();
    store.delete(&old, true).unwrap();
    assert!(store.get(&old).unwrap().is_none());
    assert_eq!(store.get(&new).unwrap().unwrap().supersedes, None);
    assert!(store.links(&new).unwrap().is_empty());
    assert!(store.delete("missing", false).is_err());
}

#[test]
fn ids_resolve_by_exact_value_or_a_unique_end_or_start() {
    let (_tmp, _db, store) = store();
    for (id, text) in [("11112222aaaa0001", "first"), ("11112222aaaa0002", "second"), ("9999000000000003", "third")] {
        let mut n = NewMemory::new(text, MemoryType::Fact);
        n.id = Some(id.into());
        store.insert(&n).unwrap();
    }
    assert_eq!(store.resolve("11112222aaaa0001").unwrap().content, "first");
    assert_eq!(store.resolve("0002").unwrap().content, "second");
    assert_eq!(store.resolve("99990000").unwrap().content, "third");
    assert!(matches!(store.resolve("11112222"), Err(MemoryError::Ambiguous(..))));
    assert!(matches!(store.resolve("abc"), Err(MemoryError::NotFound(_))));
    assert!(matches!(store.resolve("ffffffff"), Err(MemoryError::NotFound(_))));
    // A deleted memory is found by its whole id only.
    store.delete("9999000000000003", false).unwrap();
    assert!(store.resolve("99990000").is_err());
    assert_eq!(store.resolve("9999000000000003").unwrap().content, "third");
}

#[test]
fn agent_memory_is_per_role_deduplicated_and_clearable() {
    let (_tmp, _db, store) = store();
    assert!(store.add_agent(Role::Reviewer, "check the lockfile", MemoryType::Fact, &["s:1".into()]).unwrap());
    assert!(!store.add_agent(Role::Reviewer, "check the lockfile", MemoryType::Fact, &[]).unwrap());
    assert!(store.add_agent(Role::Worker, "check the lockfile", MemoryType::Fact, &[]).unwrap());
    assert!(store.add_agent(Role::Reviewer, &"x".repeat(201), MemoryType::Fact, &[]).is_err());
    let mine = store.agent_memories(Role::Reviewer).unwrap();
    assert_eq!((mine.len(), mine[0].sources.clone()), (1, vec!["s:1".to_string()]));
    assert_eq!(store.clear_agent(Role::Reviewer).unwrap(), 1);
    assert!(store.agent_memories(Role::Reviewer).unwrap().is_empty());
    assert_eq!(store.agent_memories(Role::Worker).unwrap().len(), 1);
}

#[test]
fn the_last_finished_run_gives_the_marks_to_continue_from() {
    let (_tmp, _db, store) = store();
    assert_eq!(store.last_run().unwrap(), RunMark::default());
    for (n, d) in [(1, "d1"), (2, "d2")] {
        store
            .record_run(&RunRecord {
                started_at: n,
                mark: RunMark { through_decision: Some(d.into()), through_summary_at: Some(n * 10) },
                ..Default::default()
            })
            .unwrap();
    }
    assert_eq!(
        store.last_run().unwrap(),
        RunMark { through_decision: Some("d2".into()), through_summary_at: Some(20) }
    );
}

#[test]
fn memories_survive_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("teff.db");
    let id = {
        let db = Arc::new(Db::open(&path).unwrap());
        let store = MemoryStore::new(db);
        let mut n = NewMemory::new("tabs in Go", MemoryType::Convention);
        n.sot_tags = vec!["GO".into()];
        n.symbols = vec!["sym".into()];
        n.sources = vec!["d1".into()];
        store.insert(&n).unwrap().id
    };
    let store = MemoryStore::new(Arc::new(Db::open(&path).unwrap()));
    let all = store.list(&Filter::default()).unwrap();
    assert_eq!(all.len(), 1);
    let m = &all[0];
    assert_eq!((m.id.as_str(), m.content.as_str(), m.kind), (id.as_str(), "tabs in Go", MemoryType::Convention));
    assert_eq!((m.sot_tags.clone(), m.symbols.clone(), m.sources.clone()), (vec!["GO".to_string()], vec!["sym".to_string()], vec!["d1".to_string()]));
    assert_eq!(store.search("tabs", 5).unwrap().len(), 1);
}

#[test]
fn the_gate_source_serves_fresh_memories_and_failed_turns_by_path() {
    use teff_core::gate::MemorySource;
    use teff_core::memory::GateMemory;
    let (_tmp, db, store) = store();
    let store = Arc::new(store);
    let mut n = NewMemory::new("Go files use tabs", MemoryType::Convention);
    n.sot_tags = vec!["GO".into()];
    let m = store.insert(&n).unwrap();
    let stale = add(&store, "Go files use spaces", MemoryType::Convention, &[]);
    store.set_staleness(&stale, Staleness::Stale).unwrap();
    let source = GateMemory::new(store.clone());
    let got = source.candidates("indent Go files", 5);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].id.as_str(), got[0].content.as_str(), got[0].kind.as_str()), (m.id.as_str(), "Go files use tabs", "convention"));
    assert_eq!(got[0].tags, ["GO"]);

    session(&db, "s1", None, "orchestrator");
    summary(&db, "s1", 1, "FAILURE", "the parser test failed", &[], 1);
    summary(&db, "s1", 2, "SUCCESS", "fine", &[], 2);
    db.write(|tx| {
        for (turn, path) in [(1, "src/parser.rs"), (2, "src/parser.rs")] {
            tx.execute(
                "INSERT INTO turn_facts (id, session_id, turn, seq, kind, paths, created_at)
                 VALUES (?1, 's1', ?2, 1, 'tool', ?3, 0)",
                (format!("f{turn}"), turn, format!("[\"{path}\"]")),
            )?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(source.failures(&["src/parser.rs".into()]), ["the parser test failed"]);
    assert_eq!(source.failures(&["src/".into()]), ["the parser test failed"]);
    assert!(source.failures(&["other.rs".into()]).is_empty());
}
