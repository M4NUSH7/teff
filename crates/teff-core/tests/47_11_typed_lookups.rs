//! `latest` and `timeline` over the recall rows and the supersedes links, with no model (47-11).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::cards::MemCard;
use teff_core::memory::lookup::{self, Timeline};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::route::Scope;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;
const DAY: i64 = 86_400_000;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    index: RecallIndex,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    Rig { _tmp: tmp, db, index }
}

fn row(id: &str, kind: RecallKind, at: i64, tag: &str, path: &str, valid_to: Option<i64>) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind,
        at,
        line: format!("line of {id}"),
        body: String::new(),
        keys: Keys { tag: tag.into(), path: path.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to,
    }
}

fn scope(tags: &[&str], paths: &[&str]) -> Scope {
    Scope {
        tags: tags.iter().map(|t| t.to_string()).collect(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        ..Scope::default()
    }
}

fn ids(cards: &[MemCard]) -> Vec<String> {
    cards.iter().map(|c| c.id.clone()).collect()
}

/// One memory per entry of `times`, each superseding the one before; their recall ids, oldest first.
fn chain(r: &Rig, tag: &str, times: &[i64]) -> Vec<String> {
    let store = MemoryStore::new(r.db.clone());
    let mut made: Vec<String> = Vec::new();
    for (i, at) in times.iter().enumerate() {
        let mut n = NewMemory::new(&format!("chain {tag} step {i}"), MemoryType::Decision);
        n.sot_tags = vec![tag.to_string()];
        n.created_at = Some(*at);
        n.supersedes = made.last().cloned();
        made.push(store.insert(&n).unwrap().id);
    }
    r.index.reindex(false).unwrap();
    made.into_iter().map(|id| format!("mem:{id}")).collect()
}

#[test]
fn latest_returns_the_newest_live_row_in_scope() {
    let r = rig();
    r.index.upsert(&row("mem:old", RecallKind::Memory, T0, "GATE", "", None)).unwrap();
    r.index.upsert(&row("mem:mid", RecallKind::Memory, T0 + DAY, "GATE", "", None)).unwrap();
    r.index.upsert(&row("mem:new", RecallKind::Memory, T0 + 2 * DAY, "GATE", "", Some(T0 + 3 * DAY))).unwrap();
    assert_eq!(ids(&lookup::latest(&r.db, &scope(&["GATE"], &[]), 1).unwrap()), ["mem:mid"]);
    assert_eq!(ids(&lookup::latest(&r.db, &scope(&["GATE"], &[]), 5).unwrap()), ["mem:mid", "mem:old"]);
}

#[test]
fn latest_ignores_turn_rows_and_out_of_scope_rows() {
    let r = rig();
    r.index.upsert(&row("mem:a", RecallKind::Memory, T0, "GATE", "", None)).unwrap();
    r.index.upsert(&row("turn:s1:1", RecallKind::Summary, T0 + DAY, "GATE", "", None)).unwrap();
    r.index.upsert(&row("mem:untagged", RecallKind::Memory, T0 + 2 * DAY, "", "", None)).unwrap();
    assert_eq!(ids(&lookup::latest(&r.db, &scope(&["GATE"], &[]), 5).unwrap()), ["mem:a"]);
}

#[test]
fn latest_respects_the_time_window() {
    let r = rig();
    r.index.upsert(&row("mem:a", RecallKind::Memory, T0, "GATE", "", None)).unwrap();
    let mut s = scope(&["GATE"], &[]);
    s.since = Some(T0 + DAY);
    assert!(lookup::latest(&r.db, &s, 5).unwrap().is_empty());
    s.since = Some(T0);
    assert_eq!(ids(&lookup::latest(&r.db, &s, 5).unwrap()), ["mem:a"]);
}

#[test]
fn timeline_orders_oldest_first_and_groups_supersedes_chains() {
    let r = rig();
    let made = chain(&r, "GATE", &[T0, T0 + DAY, T0 + 2 * DAY]);
    r.index.upsert(&row("commit:abcdef01", RecallKind::Commit, T0 + DAY + DAY / 2, "GATE", "", None)).unwrap();
    let t = lookup::timeline(&r.db, &scope(&["GATE"], &[])).unwrap();
    assert!(!t.titles_only);
    let groups: Vec<Vec<String>> = t.groups.iter().map(|g| ids(g)).collect();
    assert_eq!(groups, [made, vec!["commit:abcdef01".to_string()]]);
}

#[test]
fn timeline_includes_superseded_rows() {
    let r = rig();
    let made = chain(&r, "GATE", &[T0, T0 + DAY]);
    let t = lookup::timeline(&r.db, &scope(&["GATE"], &[])).unwrap();
    let all: Vec<String> = t.groups.iter().flat_map(|g| ids(g)).collect();
    assert!(all.contains(&made[0]), "the superseded member is present: {all:?}");
}

#[test]
fn timeline_with_more_than_twenty_groups_is_titles_only() {
    let r = rig();
    let made = chain(&r, "GATE", &[T0, T0 + DAY]);
    for i in 0..24 {
        r.index.upsert(&row(&format!("commit:{i:08x}"), RecallKind::Commit, T0 + 3 * DAY + i, "GATE", "", None)).unwrap();
    }
    let t: Timeline = lookup::timeline(&r.db, &scope(&["GATE"], &[])).unwrap();
    assert!(t.titles_only);
    assert_eq!(t.groups.len(), 25);
    assert!(t.groups.iter().all(|g| g.len() == 1), "one card each");
    assert_eq!(ids(&t.groups[0]), [made[1].clone()], "a chain shows its newest");
}

#[test]
fn path_scope_matches_globs() {
    let r = rig();
    r.index.upsert(&row("mem:p1", RecallKind::Memory, T0, "", "src/a/x.rs", None)).unwrap();
    r.index.upsert(&row("mem:p2", RecallKind::Memory, T0 + DAY, "", "src/b/y.rs", None)).unwrap();
    assert_eq!(ids(&lookup::latest(&r.db, &scope(&[], &["src/a/**"]), 5).unwrap()), ["mem:p1"]);
}

#[test]
fn an_empty_scope_matches_nothing() {
    let r = rig();
    r.index.upsert(&row("mem:a", RecallKind::Memory, T0, "GATE", "src/a.rs", None)).unwrap();
    assert!(lookup::latest(&r.db, &Scope::default(), 5).unwrap().is_empty());
    let t = lookup::timeline(&r.db, &Scope::default()).unwrap();
    assert!(t.groups.is_empty() && !t.titles_only);
}

#[test]
fn no_model_is_involved() {
    let _latest: fn(&Db, &Scope, usize) -> teff_core::memory::Result<Vec<MemCard>> = lookup::latest;
    let _timeline: fn(&Db, &Scope) -> teff_core::memory::Result<Timeline> = lookup::timeline;
    let r = rig();
    r.index.upsert(&row("mem:a", RecallKind::Memory, T0, "GATE", "", None)).unwrap();
    assert_eq!(lookup::latest(&r.db, &scope(&["GATE"], &[]), 1).unwrap().len(), 1);
}
