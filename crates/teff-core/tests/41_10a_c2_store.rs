//! Corpus C2: a seeded synthetic store with planted facts of known ids.

use std::collections::BTreeSet;
use std::path::Path;

use teff_core::config::RecallWeights;
use teff_core::memory::MemoryStore;
use teff_core::memory::c2::{C2Store, EventKind, codeword, generate_c2};
use teff_core::memory::recall::{Query, RecallIndex};
use teff_store::Db;

const SIZE: usize = 1000;

fn build(dir: &Path, seed: u64) -> C2Store {
    generate_c2(&dir.join("store"), seed, SIZE).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"))
}

fn rows(db: &Db) -> Vec<(String, String, String)> {
    db.flush().unwrap();
    db.read(|c| {
        let mut stmt = c.prepare("SELECT id, line, body FROM recall_rows ORDER BY id")?;
        let found = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        Ok(found.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

#[test]
fn a_size_under_1000_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let err = generate_c2(&tmp.path().join("store"), 47, 999).err().expect("a size of 999 is refused");
    assert!(err.contains("at least 1000"), "{err}");
}

#[test]
fn the_store_has_exactly_the_requested_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    store.db.flush().unwrap();
    let count: i64 = store.db.read(|c| Ok(c.query_row("SELECT count(*) FROM recall_rows", [], |r| r.get(0))?)).unwrap();
    assert_eq!(count, 1000);
    assert_eq!((store.seed, store.size), (47, 1000));
}

#[test]
fn the_same_seed_gives_the_same_store() {
    let tmp = tempfile::tempdir().unwrap();
    let a = build(&tmp.path().join("a"), 47);
    let b = build(&tmp.path().join("b"), 47);
    assert_eq!(a.plan, b.plan);
    let codes = |s: &C2Store| s.plan.events.iter().map(|e| (e.code.clone(), e.gold.clone())).collect::<Vec<_>>();
    assert_eq!(codes(&a), codes(&b));
    let (rows_a, rows_b) = (rows(&a.db), rows(&b.db));
    assert_eq!(rows_a.len(), rows_b.len());
    let key = |r: &[(String, String, String)]| r.iter().map(|(id, line, _)| (id.clone(), line.clone())).collect::<Vec<_>>();
    assert_eq!(key(&rows_a), key(&rows_b));
}

#[test]
fn another_seed_gives_other_codes() {
    let tmp = tempfile::tempdir().unwrap();
    let a = build(&tmp.path().join("a"), 47);
    let b = build(&tmp.path().join("b"), 48);
    let words = |s: &C2Store| {
        s.plan.events.iter().flat_map(|e| std::iter::once(e.code.clone()).chain(e.code2.clone())).collect::<BTreeSet<_>>()
    };
    let shared: Vec<_> = words(&a).intersection(&words(&b)).cloned().collect();
    assert!(shared.is_empty(), "shared code words: {shared:?}");
    assert_ne!(codeword(47, 0), codeword(48, 0));
}

#[test]
fn the_plan_has_the_pinned_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    let pinned = [
        (EventKind::Who, 80),
        (EventKind::When, 80),
        (EventKind::Why, 100),
        (EventKind::Where, 80),
        (EventKind::Decision, 100),
        (EventKind::Tried, 80),
        (EventKind::Failed, 100),
        (EventKind::Superseded, 60),
        (EventKind::MultiHop, 60),
    ];
    for (kind, want) in pinned {
        let got = store.plan.events.iter().filter(|e| e.kind == kind).count();
        assert_eq!(got, want, "{}", kind.as_str());
    }
    assert_eq!(store.plan.events.len(), 740);
    let multi = store.plan.events.iter().filter(|e| e.kind == EventKind::MultiHop);
    assert!(multi.into_iter().all(|e| e.code2.is_some() && e.gold.len() == 2));
}

#[test]
fn every_planted_gold_id_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    let ids: BTreeSet<String> = rows(&store.db).into_iter().map(|(id, _, _)| id).collect();
    let mut checked = 0;
    for event in &store.plan.events {
        assert!(!event.gold.is_empty(), "event {} has no gold id", event.index);
        for gold in &event.gold {
            assert!(ids.contains(gold), "gold id {gold} of event {} is not a recall row", event.index);
            checked += 1;
        }
    }
    assert!(checked >= 740, "only {checked} gold ids");
}

#[test]
fn a_code_word_finds_its_gold_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    let index = RecallIndex::new(store.db.clone(), RecallWeights::default());
    let events = &store.plan.events;
    let mut picked: Vec<usize> = (0..20).map(|n| n * events.len() / 20).collect();
    for kind in [
        EventKind::Who,
        EventKind::When,
        EventKind::Why,
        EventKind::Where,
        EventKind::Decision,
        EventKind::Tried,
        EventKind::Failed,
        EventKind::Superseded,
        EventKind::MultiHop,
    ] {
        picked.extend(events.iter().position(|e| e.kind == kind));
    }
    for n in picked {
        let event = &events[n];
        let words: Vec<String> = std::iter::once(event.code.clone()).chain(event.code2.clone()).collect();
        let query = Query { words, limit: 20, ..Query::default() };
        let found: BTreeSet<String> = index.query(&query).unwrap().into_iter().map(|h| h.id).collect();
        for gold in &event.gold {
            assert!(found.contains(gold), "event {n} ({}): {gold} not found by its code word, got {found:?}", event.kind.as_str());
        }
    }
}

#[test]
fn a_superseded_pair_is_linked() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    let memories = MemoryStore::new(store.db.clone());
    let pairs: Vec<_> = store.plan.events.iter().filter(|e| e.kind == EventKind::Superseded).collect();
    assert_eq!(pairs.len(), 60);
    for event in pairs {
        assert_eq!(event.gold.len(), 1, "the gold of a superseded event is the second row only");
        let id = event.gold[0].strip_prefix("mem:").expect("a superseded gold id is a memory id");
        let newer = memories.get(id).unwrap().expect("the gold memory exists");
        let old_id = newer.supersedes.clone().expect("the newer memory supersedes the first");
        let older = memories.get(&old_id).unwrap().expect("the superseded memory exists");
        assert!(older.content.contains(&event.code), "{} does not name {}", older.content, event.code);
        assert!(newer.content.contains(&event.code), "{} does not name {}", newer.content, event.code);
    }
}

#[test]
fn no_planted_text_leaks_an_id_or_a_vendor() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path(), 47);
    // Vendor names are built from fragments so this file never spells one.
    let vendors = [["cla", "ude"].concat(), ["open", "ai"].concat(), ["gem", "ini"].concat()];
    for (id, line, body) in rows(&store.db) {
        for text in [line.to_lowercase(), body.to_lowercase()] {
            for form in ["mem:", "dec:", "turn:"] {
                for (at, _) in text.match_indices(form) {
                    let next = text[at + form.len()..].chars().next();
                    assert!(!next.is_some_and(char::is_alphanumeric), "{id}: a typed id in {text:?}");
                }
            }
            for vendor in &vendors {
                assert!(!text.contains(vendor.as_str()), "{id}: vendor word {vendor} in {text:?}");
            }
        }
    }
}
