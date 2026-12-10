//! The trigram fallback of the recall index (24/09): partial paths, plurals, the below-3 rule, merge order.

#[path = "memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::recall::{Filters, Keys, Query, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::{Trust, VerifyState};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;

fn index() -> (tempfile::TempDir, Arc<Db>, RecallIndex) {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    (tmp, db, index)
}

fn row(id: &str, line: &str, path: &str, at: i64) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind: RecallKind::Memory,
        at,
        line: line.into(),
        body: String::new(),
        keys: Keys { path: path.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to: None,
    }
}

fn ids(index: &RecallIndex, words: &[&str]) -> Vec<String> {
    let q = Query { words: words.iter().map(|w| w.to_string()).collect(), limit: 10, ..Query::default() };
    index.query(&q).unwrap().into_iter().map(|h| h.id).collect()
}

#[test]
fn a_partial_path_finds_the_row_the_main_query_cannot() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:p", "recall module notes", "crates/teff-core/src/memory/recall/mod.rs", T0)).unwrap();
    index.upsert(&row("mem:q", "unrelated line", "docs/other.md", T0)).unwrap();
    assert_eq!(ids(&index, &["emory/recall/mo"]), ["mem:p"]);
}

#[test]
fn plural_and_singular_queries_find_each_other() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:one", "the decision was logged", "", T0)).unwrap();
    index.upsert(&row("mem:two", "all decisions are logged", "", T0 + 1)).unwrap();
    index.upsert(&row("mem:three", "a query for the gate", "", T0 + 2)).unwrap();
    // "decisions" has no token match in "decision"; its singular does
    assert!(ids(&index, &["decisions"]).contains(&"mem:one".to_string()));
    // "decision" has no token match in "decisions"; the substring does
    assert!(ids(&index, &["decision"]).contains(&"mem:two".to_string()));
    // "queries" -> "query"
    assert_eq!(ids(&index, &["queries"]), ["mem:three"]);
}

#[test]
fn the_fallback_runs_only_below_three_main_hits() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:a", "gate one", "", T0)).unwrap();
    index.upsert(&row("mem:b", "gate two", "", T0 + 1)).unwrap();
    index.upsert(&row("mem:far", "gatekeeper only", "", T0 + 2)).unwrap();
    // two main hits: the fallback adds the substring row
    let two = ids(&index, &["gate"]);
    assert_eq!(two.len(), 3);
    assert!(two.contains(&"mem:far".to_string()));
    // three main hits: the fallback stays out
    index.upsert(&row("mem:c", "gate three", "", T0 + 3)).unwrap();
    let three = ids(&index, &["gate"]);
    assert_eq!(three.len(), 3);
    assert!(!three.contains(&"mem:far".to_string()));
}

#[test]
fn fallback_hits_go_after_the_main_hits_without_repeats() {
    let (_tmp, _db, index) = index();
    // the substring row is newer and shorter: it would lead on any shared order, but it is a fallback hit
    index.upsert(&row("mem:fallback", "gatekeeper", "", T0 + 10)).unwrap();
    index.upsert(&row("mem:main", "a long line that mentions gate once among other words", "", T0)).unwrap();
    assert_eq!(ids(&index, &["gate"]), ["mem:main", "mem:fallback"]);
}

#[test]
fn the_fallback_respects_the_limit_and_the_filters() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:a", "gate one", "", T0)).unwrap();
    index.upsert(&row("mem:b", "gatekeeper", "", T0 + 1)).unwrap();
    let mut other = row("dec:c", "gatekeeper too", "", T0 + 2);
    other.kind = RecallKind::Decision;
    index.upsert(&other).unwrap();
    let limited = Query { words: vec!["gate".into()], limit: 2, ..Query::default() };
    assert_eq!(index.query(&limited).unwrap().len(), 2);
    let memories = Query {
        words: vec!["gate".into()],
        limit: 10,
        filters: Filters { kind: Some("memory".into()), ..Filters::default() },
        ..Query::default()
    };
    let found: Vec<String> = index.query(&memories).unwrap().into_iter().map(|h| h.id).collect();
    assert_eq!(found, ["mem:a", "mem:b"]);
}

#[test]
fn words_under_three_characters_never_reach_the_fallback() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:a", "gate one", "", T0)).unwrap();
    assert!(ids(&index, &["ga"]).is_empty());
}

#[test]
fn reindex_fills_the_table_and_remove_and_update_keep_it_in_step() {
    let (_tmp, db, index) = index();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "plan gate refused request type", &["gate"], T0);
    index.reindex(true).unwrap();
    // "gat" is no token of the row: only the trigram table finds it
    assert_eq!(ids(&index, &["gat"]), ["dec:d1"]);
    index.upsert(&row("mem:x", "needle in a haystack", "", T0)).unwrap();
    assert_eq!(ids(&index, &["eedle"]), ["mem:x"]);
    index.upsert(&row("mem:x", "something else entirely", "", T0)).unwrap();
    assert!(ids(&index, &["eedle"]).is_empty());
    index.remove("mem:x").unwrap();
    assert!(ids(&index, &["ometh"]).is_empty());
}

#[test]
fn an_incremental_reindex_touches_only_the_trigram_rows_it_added() {
    let (_tmp, db, index) = index();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "plan gate refused request type", &["gate"], T0);
    index.reindex(true).unwrap();
    // a marker only a refill of the old row would overwrite
    db.write(|tx| {
        tx.execute("UPDATE recall_tri SET line = 'zzmarkerzz' WHERE id = 'dec:d1'", [])?;
        Ok(())
    })
    .unwrap();
    decision(&db, "d2", "s1", 2, "quokka migration finished", &[], T0 + 1);
    let report = index.reindex(false).unwrap();
    assert!(!report.full);
    assert_eq!(ids(&index, &["markerz"]), ["dec:d1"], "the old row's trigram entry stays");
    assert_eq!(ids(&index, &["uokka"]), ["dec:d2"], "the added row is found by trigram");
}

#[test]
fn trigger_writes_to_recall_rows_reach_the_trigram_table() {
    let (_tmp, db, index) = index();
    session(&db, "s1", None, "orchestrator");
    index.reindex(true).unwrap();
    db.write(|tx| {
        tx.execute(
            "INSERT INTO memories (id, content, type, sources, created_at, updated_at) VALUES ('m1', 'quokka migration notes', 'fact', '[]', 1, 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(ids(&index, &["uokka"]), ["mem:m1"], "an insert through the 0022 trigger is found");
    db.write(|tx| {
        tx.execute("UPDATE memories SET content = 'narwhal migration notes', updated_at = 2 WHERE id = 'm1'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(ids(&index, &["arwha"]), ["mem:m1"], "the new text is found");
    assert!(ids(&index, &["uokka"]).is_empty(), "the old text is gone");

    summary(&db, "s1", 1, "SUCCESS", "turn without paths", &[], T0);
    assert!(ids(&index, &["eff-core/src/l"]).is_empty());
    db.write(|tx| {
        tx.execute(
            "INSERT INTO turn_facts (id, session_id, turn, seq, kind, paths, created_at) VALUES ('f1', 's1', 1, 1, 'tool', '[\"crates/teff-core/src/lib.rs\"]', 0)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(ids(&index, &["eff-core/src/l"]), ["turn:s1:1"], "the keys_path set by the turn_facts trigger is found");

    db.write(|tx| {
        tx.execute("DELETE FROM memories WHERE id = 'm1'", [])?;
        Ok(())
    })
    .unwrap();
    assert!(ids(&index, &["arwha"]).is_empty(), "a delete through the trigger drops the entry");
}
