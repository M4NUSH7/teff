//! Recall query options: AND then OR, stemming, the score floor and the eval scorer (47-02a).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::eval::{EvalSet, score_on_index};
use teff_core::memory::recall::{Filters, Keys, MatchMode, MatchOpts, Query, RecallIndex, RecallKind, RecallRow};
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

fn q(words: &[&str]) -> Query {
    Query { words: words.iter().map(|w| w.to_string()).collect(), limit: 10, ..Query::default() }
}

fn ids(hits: Vec<teff_core::memory::recall::Hit>) -> Vec<String> {
    hits.into_iter().map(|h| h.id).collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn stem_tables(db: &Db) -> i64 {
    count(db, "SELECT count(*) FROM sqlite_master WHERE name = 'recall_stem'")
}

#[test]
fn default_query_is_unchanged() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:a", "alpha beta together", "", T0)).unwrap();
    index.upsert(&row("mem:b", "alpha only", "", T0 + 1)).unwrap();
    index.upsert(&row("mem:c", "beta only", "", T0 + 2)).unwrap();
    index.upsert(&row("mem:p", "recall module notes", "crates/teff-core/src/memory/recall/mod.rs", T0 + 3)).unwrap();
    index.upsert(&row("mem:far", "gatekeeper only", "", T0 + 4)).unwrap();
    for words in [&["alpha", "beta"][..], &["alpha"], &["emory/recall/mo"], &["gate"], &["queries"]] {
        let query = q(words);
        let old = ids(index.query(&query).unwrap());
        assert_eq!(old, ids(index.query_with(&query, &MatchOpts::default()).unwrap()), "{words:?}");
    }
    assert_eq!(sorted(ids(index.query(&q(&["alpha", "beta"])).unwrap())), ["mem:a", "mem:b", "mem:c"], "OR semantics");
    assert_eq!(ids(index.query(&q(&["emory/recall/mo"])).unwrap()), ["mem:p"], "trigram fallback intact");
}

#[test]
fn and_then_or_puts_rows_with_all_words_first() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:alpha", "alpha only", "", T0 + 5)).unwrap();
    index.upsert(&row("mem:beta", "beta only", "", T0 + 6)).unwrap();
    index.upsert(&row("mem:both", "alpha and beta together", "", T0)).unwrap();
    let opts = MatchOpts { mode: MatchMode::AndThenOr, stem: false, floor: false };
    let found = ids(index.query_with(&q(&["alpha", "beta"]), &opts).unwrap());
    assert_eq!(found.first().map(String::as_str), Some("mem:both"), "{found:?}");
}

#[test]
fn falls_back_to_or_when_no_row_has_all_words() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:alpha", "alpha only", "", T0)).unwrap();
    index.upsert(&row("mem:beta", "beta only", "", T0 + 1)).unwrap();
    let opts = MatchOpts { mode: MatchMode::AndThenOr, stem: false, floor: false };
    let found = sorted(ids(index.query_with(&q(&["alpha", "beta"]), &opts).unwrap()));
    assert_eq!(found, ["mem:alpha", "mem:beta"]);
}

#[test]
fn stem_matches_plural_and_tense() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:q", "the query planner", "", T0)).unwrap();
    index.upsert(&row("mem:i", "build the index", "", T0 + 1)).unwrap();
    let opts = MatchOpts { mode: MatchMode::Or, stem: true, floor: false };
    assert_eq!(ids(index.query_with(&q(&["queries"]), &opts).unwrap()), ["mem:q"]);
    assert_eq!(ids(index.query_with(&q(&["indexed"]), &opts).unwrap()), ["mem:i"]);
}

#[test]
fn stem_table_is_created_lazily_and_follows_writes() {
    let (_tmp, db, index) = index();
    index.upsert(&row("mem:q", "the query planner", "", T0)).unwrap();
    assert_eq!(stem_tables(&db), 0);
    index.query(&q(&["query"])).unwrap();
    assert_eq!(stem_tables(&db), 0, "an unstemmed query leaves it out");
    let opts = MatchOpts { mode: MatchMode::Or, stem: true, floor: false };
    assert_eq!(ids(index.query_with(&q(&["queries"]), &opts).unwrap()), ["mem:q"]);
    assert_eq!(stem_tables(&db), 1);
    index.upsert(&row("mem:new", "queries are fast", "", T0 + 1)).unwrap();
    assert_eq!(sorted(ids(index.query_with(&q(&["queries"]), &opts).unwrap())), ["mem:new", "mem:q"]);
    index.upsert(&row("mem:new", "nothing to see", "", T0 + 1)).unwrap();
    assert_eq!(ids(index.query_with(&q(&["queries"]), &opts).unwrap()), ["mem:q"], "an update is seen");
    index.remove("mem:q").unwrap();
    assert!(index.query_with(&q(&["queries"]), &opts).unwrap().is_empty(), "a delete is seen");
}

fn weak_index() -> (tempfile::TempDir, Arc<Db>, RecallIndex) {
    let (tmp, db, index) = index();
    for i in 0..12 {
        index.upsert(&row(&format!("mem:c{i}"), &format!("common word row {i}"), "", T0 + i)).unwrap();
    }
    index.upsert(&row("mem:rare", "zebra crossing", "", T0 + 20)).unwrap();
    (tmp, db, index.with_floor(0.5))
}

#[test]
fn floor_drops_weak_hits_so_the_result_is_empty() {
    let (_tmp, _db, index) = weak_index();
    let with_floor = MatchOpts::recall();
    let without = MatchOpts { floor: false, ..MatchOpts::recall() };
    assert!(index.query_with(&q(&["common"]), &with_floor).unwrap().is_empty(), "a word in every row is a weak match");
    assert!(!index.query_with(&q(&["common"]), &without).unwrap().is_empty());
    assert_eq!(ids(index.query_with(&q(&["zebra"]), &with_floor).unwrap()), ["mem:rare"], "a strong match stays");
}

#[test]
fn filter_only_query_ignores_floor() {
    let (_tmp, _db, index) = index();
    index.upsert(&row("mem:a", "first", "src/a.rs", T0)).unwrap();
    index.upsert(&row("mem:b", "second", "src/b.rs", T0 + 1)).unwrap();
    let index = index.with_floor(1.0e6);
    let query = Query { filters: Filters { path: Some("src/a.rs".into()), ..Filters::default() }, limit: 10, ..Query::default() };
    assert_eq!(ids(index.query_with(&query, &MatchOpts::recall()).unwrap()), ["mem:a"]);
}

const SET: &str = r#"
[[question]]
id = "abstain"
category = "abstention"
text = "module banner colour"
pinned_commit = "abc1234"
pinned_date = "2026-11-07"
gold = []
phrased_by = "author"

[[question]]
id = "answer"
category = "who"
text = "zebra crossing"
pinned_commit = "abc1234"
pinned_date = "2026-11-07"
gold = ["mem:rare"]
phrased_by = "author"
"#;

#[test]
fn eval_scorer_counts_abstention_under_the_floor() {
    let (_tmp, _db, index) = index();
    for i in 0..12 {
        index.upsert(&row(&format!("mem:c{i}"), &format!("module notes row {i}"), "", T0 + i)).unwrap();
    }
    index.upsert(&row("mem:rare", "zebra crossing module", "", T0 + 20)).unwrap();
    let index = index.with_floor(0.5);
    let report = score_on_index(&EvalSet::parse(SET).unwrap(), &index).unwrap();
    assert!(report.misses.is_empty(), "misses: {:?}", report.misses);
    assert_eq!((report.overall.hits, report.overall.n), (2, 2));
}
