//! Questions generated for a C2 store: shares, order, phrasing, no leaked answers, and the file format.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use teff_core::config::RecallWeights;
use teff_core::memory::c2::{C2Store, PlantedEvent, codeword, generate_c2};
use teff_core::memory::c2_questions::{c2_questions, to_toml};
use teff_core::memory::eval::{Category, EvalSet, Phrasing};
use teff_core::memory::recall::{Query, RecallIndex};

const SEED: u64 = 47;
const SIZE: usize = 1000;

fn build(dir: &Path) -> C2Store {
    generate_c2(&dir.join("store"), SEED, SIZE).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"))
}

/// The planted event each question asks about, in question order; `None` for an abstention question.
fn events_of<'a>(store: &'a C2Store, set: &EvalSet) -> Vec<Option<&'a PlantedEvent>> {
    let mut queues: BTreeMap<Category, std::vec::IntoIter<&PlantedEvent>> = BTreeMap::new();
    for category in Category::ALL {
        let events: Vec<&PlantedEvent> = store.plan.events.iter().filter(|e| e.kind.category() == category).collect();
        queues.insert(category, events.into_iter());
    }
    set.questions
        .iter()
        .map(|q| match q.category {
            Category::Abstention => None,
            category => Some(queues.get_mut(&category).and_then(Iterator::next).unwrap_or_else(|| panic!("{}: more questions than events", q.id))),
        })
        .collect()
}

#[test]
fn eight_hundred_questions_with_the_pinned_shares() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    let counts: Vec<usize> = Category::ALL.iter().map(|c| set.questions.iter().filter(|q| q.category == *c).count()).collect();
    assert_eq!(counts, [80, 80, 100, 80, 100, 80, 100, 60, 60, 60]);
    assert_eq!(c2_questions(&store, 5000).questions.len(), 800, "a count over 800 is cut at 800");
}

#[test]
fn a_shorter_list_is_a_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let full = c2_questions(&store, 800);
    let short = c2_questions(&store, 80);
    assert_eq!(short.questions.len(), 80);
    assert_eq!(short.questions[..], full.questions[..80]);
}

#[test]
fn half_are_second_phrased() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    assert_eq!(set.questions.iter().filter(|q| q.phrased_by == Phrasing::Second).count(), 400);
}

#[test]
fn no_question_quotes_a_gold_id_or_a_person() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    for (q, event) in set.questions.iter().zip(events_of(&store, &set)) {
        for form in ["mem:", "dec:", "turn:"] {
            assert!(!q.text.contains(form), "{}: {:?} holds {form}", q.id, q.text);
        }
        for gold in &q.gold {
            assert!(!q.text.contains(gold.as_str()), "{}: {:?} quotes {gold}", q.id, q.text);
        }
        if let Some(event) = event {
            let lower = q.text.to_lowercase();
            let words: BTreeSet<&str> = lower.split(|c: char| !c.is_alphanumeric()).collect();
            assert!(!words.contains(event.person.to_lowercase().as_str()), "{}: {:?} names {}", q.id, q.text, event.person);
        }
    }
}

#[test]
fn every_non_abstention_question_names_its_code_word_and_has_gold() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    let mut asked = 0;
    for (q, event) in set.questions.iter().zip(events_of(&store, &set)) {
        let Some(event) = event else { continue };
        assert!(q.text.contains(&event.code), "{}: {:?} lacks {}", q.id, q.text, event.code);
        if let Some(code2) = &event.code2 {
            assert!(q.text.contains(code2.as_str()), "{}: {:?} lacks {code2}", q.id, q.text);
        }
        assert_eq!(q.gold, event.gold, "{}", q.id);
        asked += 1;
    }
    assert_eq!(asked, 740);
}

#[test]
fn abstention_questions_match_no_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    let index = RecallIndex::new(store.db.clone(), RecallWeights::default());
    let planted: BTreeSet<&str> =
        store.plan.events.iter().flat_map(|e| std::iter::once(e.code.as_str()).chain(e.code2.as_deref())).collect();
    let mut seen = 0;
    for q in set.questions.iter().filter(|q| q.category == Category::Abstention) {
        assert!(q.gold.is_empty(), "{}: an abstention question has gold", q.id);
        let own = (100_000..100_800).map(|n| codeword(SEED, n)).find(|w| q.text.contains(w.as_str()));
        let own = own.unwrap_or_else(|| panic!("{}: {:?} holds no code word of an unplanted event", q.id, q.text));
        assert!(!planted.contains(own.as_str()), "{}: {own} is planted", q.id);
        let query = Query { words: vec![own.clone()], limit: 20, ..Query::default() };
        let hits = index.query(&query).unwrap();
        assert!(hits.is_empty(), "{}: {own} matched {:?}", q.id, hits.iter().map(|h| &h.id).collect::<Vec<_>>());
        seen += 1;
    }
    assert_eq!(seen, 60);
}

#[test]
fn the_set_round_trips_through_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    assert_eq!(EvalSet::parse(&to_toml(&set)), Ok(set));
}

#[test]
fn ids_and_pins_are_well_formed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = build(tmp.path());
    let set = c2_questions(&store, 800);
    assert_eq!(set.questions.len(), 800);
    let mut ids = BTreeSet::new();
    for q in &set.questions {
        let rest = q.id.strip_prefix("c2-").unwrap_or_else(|| panic!("{}: no c2- prefix", q.id));
        let (word, digits) = rest.rsplit_once('-').unwrap_or_else(|| panic!("{}: no number", q.id));
        assert_eq!(word, q.category.as_str(), "{}", q.id);
        assert!(digits.len() == 3 && digits.chars().all(|c| c.is_ascii_digit()), "{}: {digits:?} is not three digits", q.id);
        assert!(ids.insert(q.id.clone()), "{}: duplicate id", q.id);
        assert_eq!(q.pinned_commit, "c2-seed-47", "{}", q.id);
    }
}
