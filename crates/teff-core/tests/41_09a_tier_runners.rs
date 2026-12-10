//! Tiers T0 and T1: the store id, gold resolution, loss stages and the report text.

use std::sync::Arc;

use teff_core::config::RecallWeights;
use teff_core::memory::eval::{Category, EvalSet, score_on_index};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::tiers::{LostAt, Tier, check_same_store, resolves, run_t0, run_t1, store_id};
use teff_core::memory::{Trust, VerifyState};
use teff_store::Db;

const AT: i64 = 1_762_500_000_000;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    index: RecallIndex,
}

fn row(id: &str, kind: RecallKind, line: &str) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind,
        at: AT,
        line: line.into(),
        body: String::new(),
        keys: Keys::default(),
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(AT),
        valid_to: None,
    }
}

/// A store of three rows: `mem:a`, `dec:b` and `turn:s:1`.
fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    index.upsert(&row("mem:a", RecallKind::Memory, "zebra module owned by priya")).unwrap();
    index.upsert(&row("dec:b", RecallKind::Decision, "quartz decision about the caching layer")).unwrap();
    index.upsert(&row("turn:s:1", RecallKind::Summary, "widgets discussion during standup")).unwrap();
    Rig { _tmp: tmp, db, index }
}

fn question(id: &str, category: &str, text: &str, gold: &[&str]) -> String {
    let gold: Vec<String> = gold.iter().map(|g| format!("\"{g}\"")).collect();
    format!(
        "[[question]]\nid = \"{id}\"\ncategory = \"{category}\"\ntext = \"{text}\"\npinned_commit = \"107fee6f\"\npinned_date = \"2026-11-07\"\ngold = [{}]\nphrased_by = \"author\"\n\n",
        gold.join(", ")
    )
}

fn set_of(questions: &[String]) -> EvalSet {
    EvalSet::parse(&questions.concat()).expect("the question set parses")
}

/// The five-question set: two hit at T0, one misses on an unwritten id, one more hits, one abstains.
fn five() -> EvalSet {
    set_of(&[
        question("q1", "who", "zebra module priya", &["mem:a", "dec:b"]),
        question("q2", "when", "zebra module priya", &["mem:a", "mem:zz"]),
        question("q3", "why", "widgets standup", &["turn:s:1"]),
        question("q4", "decision", "quartz caching layer", &["dec:b"]),
        question("q5", "abstention", "quartz caching layer", &[]),
    ])
}

#[test]
fn store_id_is_sixteen_hex_and_stable() {
    let r = rig();
    let first = store_id(&r.db).unwrap();
    assert_eq!(first, store_id(&r.db).unwrap());
    assert_eq!(first.len(), 16);
    assert!(first.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')), "not lower-case hex: {first}");
}

#[test]
fn store_id_changes_when_a_row_is_added() {
    let r = rig();
    let before = store_id(&r.db).unwrap();
    r.index.upsert(&row("mem:c", RecallKind::Memory, "a fourth row")).unwrap();
    assert_ne!(before, store_id(&r.db).unwrap());
}

#[test]
fn check_same_store_accepts_equal_and_names_both_ids() {
    assert!(check_same_store("0123456789abcdef", "0123456789abcdef").is_ok());
    let err = check_same_store("0123456789abcdef", "fedcba9876543210").unwrap_err();
    assert!(err.contains("store mismatch"), "{err}");
    assert!(err.contains("0123456789abcdef") && err.contains("fedcba9876543210"), "{err}");
}

#[test]
fn resolves_is_exact_on_the_id() {
    let r = rig();
    assert!(resolves(&r.db, "mem:a").unwrap());
    assert!(!resolves(&r.db, "mem:").unwrap());
    assert!(!resolves(&r.db, "mem:A").unwrap());
}

#[test]
fn t0_hits_when_every_gold_id_resolves() {
    let r = rig();
    let t0 = run_t0(&five(), &r.db).unwrap();
    assert_eq!(t0.tier, Tier::T0);
    assert_eq!(t0.report.tier, 0);
    assert_eq!(t0.store_id, store_id(&r.db).unwrap());
    assert_eq!(t0.report.misses, vec!["q2".to_string()]);
    assert_eq!(t0.lost.len(), 1);
    let miss = &t0.lost[0];
    assert_eq!(miss.question, "q2");
    assert_eq!(miss.category, Category::When);
    assert_eq!(miss.lost_at, LostAt::NotWritten);
    assert_eq!(miss.unresolved, vec!["mem:zz".to_string()]);
    assert_eq!((t0.report.overall.hits, t0.report.overall.n), (3, 4));
}

#[test]
fn t0_does_not_score_abstention() {
    let r = rig();
    let t0 = run_t0(&five(), &r.db).unwrap();
    let abstention = t0.report.categories.iter().find(|c| c.category == Category::Abstention).unwrap();
    assert_eq!(abstention.score.n, 0);
    assert_eq!(t0.report.overall.n, 4);
    assert!(t0.false_memory.is_empty());
}

#[test]
fn t1_names_the_stage_of_each_miss() {
    let r = rig();
    // q1 hits; q2 finds mem:a but not dec:b (resolves); q3 wants an unwritten id.
    let set = set_of(&[
        question("q1", "who", "zebra module priya", &["mem:a"]),
        question("q2", "when", "zebra module priya", &["dec:b"]),
        question("q3", "why", "zebra module priya", &["mem:zz"]),
    ]);
    let base = score_on_index(&set, &r.index).unwrap();
    assert_eq!(base.misses, vec!["q2".to_string(), "q3".to_string()]);
    let t1 = run_t1(&set, &r.index, &r.db).unwrap();
    assert_eq!(t1.tier, Tier::T1);
    assert_eq!(t1.report.tier, 1);
    assert_eq!(t1.report, base);
    assert_eq!(t1.store_id, store_id(&r.db).unwrap());
    let stage = |q: &str| t1.lost.iter().find(|m| m.question == q).map(|m| m.lost_at);
    assert_eq!(stage("q2"), Some(LostAt::NotACandidate));
    assert_eq!(stage("q3"), Some(LostAt::NotWritten));
    assert_eq!(stage("q1"), None);
    let q3 = t1.lost.iter().find(|m| m.question == "q3").unwrap();
    assert_eq!(q3.unresolved, vec!["mem:zz".to_string()]);
}

#[test]
fn t1_missed_abstention_goes_to_false_memory() {
    let r = rig();
    let t1 = run_t1(&five(), &r.index, &r.db).unwrap();
    assert!(t1.report.misses.contains(&"q5".to_string()), "{:?}", t1.report.misses);
    assert!(t1.false_memory.contains(&"q5".to_string()), "{:?}", t1.false_memory);
    assert!(t1.lost.iter().all(|m| m.question != "q5"));
}

#[test]
fn render_has_the_loss_table_the_gold_line_and_the_store() {
    let r = rig();
    // Three distinct gold ids, two of which resolve.
    let set = set_of(&[
        question("q1", "who", "zebra module priya", &["mem:a", "dec:b"]),
        question("q2", "when", "zebra module priya", &["mem:zz"]),
    ]);
    let t0 = run_t0(&set, &r.db).unwrap();
    assert_eq!((t0.gold_total, t0.gold_resolved), (3, 2));
    let text = t0.render();
    assert!(text.contains("lost at"), "{text}");
    assert!(text.contains("not written"), "{text}");
    assert!(text.contains("gold ids: 2 of 3 resolve"), "{text}");
    assert!(text.contains(&format!("store {}", store_id(&r.db).unwrap())), "{text}");
}
