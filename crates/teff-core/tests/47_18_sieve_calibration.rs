//! Sieve calibration: labelled triples, the miss and pass-through rates per threshold and shape, and the adopted choice (47-18).

#[path = "suite/memory_support.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use support::*;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::c2::{C2Store, generate_c2};
use teff_core::memory::c2_questions::c2_questions;
use teff_core::memory::eval::Category;
use teff_core::memory::eval_calib::{CalibReport, CalibRow, Triple, make_triples, run};
use teff_core::memory::eval_tiers::EvalCtx;
use teff_core::memory::sieve::SieveShape;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Card, Decoded, Question};
use teff_store::Db;

const SIZE: usize = 1000;
const THRESHOLDS: [f64; 4] = [0.10, 0.20, 0.30, 0.50];
const SHAPES: [SieveShape; 2] = [SieveShape::Instructions, SieveShape::Input];

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

/// The C2 store of `seed` and 1,000 rows, and the eval context over it with `asker` under the label `scripted`.
fn ctx(seed: u64, asker: Option<Arc<Asker>>) -> (tempfile::TempDir, EvalCtx, C2Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = generate_c2(&tmp.path().join("store"), seed, SIZE).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"));
    let ctx = EvalCtx {
        db: store.db.clone(),
        root: store.dir.clone(),
        settings: Arc::new(settings()),
        seed,
        size: SIZE,
        set: None,
        source: "scripted".into(),
        padded: false,
        asker,
    };
    (tmp, ctx, store)
}

/// The id of the card in a request field: the text after the opening marker up to the first separator.
fn card_id(field: &str) -> &str {
    field.split("<<<CARD\n").nth(1).and_then(|body| body.split(" | ").next()).unwrap_or("")
}

/// A probability that depends on the card id alone and straddles every threshold.
fn prob(id: &str) -> f32 {
    let sum: usize = id.bytes().map(usize::from).sum();
    [0.05, 0.15, 0.25, 0.40, 0.90][sum % 5]
}

/// An asker answering with `f(card field)` for every question.
fn by_field(f: impl Fn(&str) -> f32 + Send + Sync + 'static) -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(move |_used, card: &Card, qs: &[Question]| {
        let p = f(&card.text);
        qs.iter().map(|_| answer(Decoded::Noul(p >= 0.5), p)).collect()
    })))
}

/// The links `(newer, older)` of the supersedes chains, as recall ids.
fn links(db: &Db) -> Vec<(String, String)> {
    db.flush().unwrap();
    let found = db
        .read(|c| {
            let mut stmt = c.prepare("SELECT id, supersedes FROM memories WHERE supersedes IS NOT NULL")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    found.into_iter().map(|(id, old)| (format!("mem:{id}"), format!("mem:{old}"))).collect()
}

/// The gold ids and every card linked to them by supersedes.
fn chain(links: &[(String, String)], gold: &[String]) -> BTreeSet<String> {
    let mut found: BTreeSet<String> = gold.iter().cloned().collect();
    loop {
        let before = found.len();
        for (newer, older) in links {
            if found.contains(newer) {
                found.insert(older.clone());
            }
            if found.contains(older) {
                found.insert(newer.clone());
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

fn row(source: &str, shape: SieveShape, threshold: f64, miss: f64) -> CalibRow {
    CalibRow { source: source.into(), shape, threshold, miss, pass_through: 0.5, mean_passed: 10.0, relevant: 400, negatives: 1600 }
}

/// Four rows of one shape, one per threshold, with these misses.
fn table(source: &str, shape: SieveShape, misses: [f64; 4]) -> Vec<CalibRow> {
    THRESHOLDS.iter().zip(misses).map(|(t, miss)| row(source, shape, *t, miss)).collect()
}

fn rate(count: usize, of: usize) -> f64 {
    count as f64 / of as f64
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

fn find(report: &CalibReport, shape: SieveShape, threshold: f64) -> &CalibRow {
    let mut hits = report.rows.iter().filter(|r| r.source == "scripted" && r.shape == shape && near(r.threshold, threshold));
    let row = hits.next().unwrap_or_else(|| panic!("no row for {shape:?} at {threshold}"));
    assert!(hits.next().is_none(), "one row per shape and threshold");
    row
}

#[test]
fn make_triples_is_deterministic_and_sized() {
    let (_a, ctx47, _) = ctx(47, None);
    let first = make_triples(&ctx47, 2000);
    assert_eq!(first.len(), 2000);
    assert_eq!(first, make_triples(&ctx47, 2000), "the same seed gives the same triples");
    let positives = first.iter().filter(|t| t.relevant).count();
    assert!((300..=500).contains(&positives), "about a fifth are relevant: {positives} of 2000");
    let (_b, ctx48, _) = ctx(48, None);
    assert_ne!(first, make_triples(&ctx48, 2000), "another seed gives other triples");
}

#[test]
fn triples_have_no_gold_among_the_negatives() {
    let (_tmp, ctx47, store) = ctx(47, None);
    let set = c2_questions(&store, 800);
    let links = links(&store.db);
    let triples: Vec<Triple> = make_triples(&ctx47, 2000);
    for t in triples.iter().filter(|t| !t.relevant) {
        let q = set.questions.iter().find(|q| q.text == t.question).unwrap_or_else(|| panic!("`{}` is not a C2 question", t.question));
        let off_limits = chain(&links, &q.gold);
        assert!(!off_limits.contains(&t.card.id), "{} is gold or in the supersedes chain of {}", t.card.id, q.id);
    }
    let negatives = triples.iter().filter(|t| !t.relevant).count();
    assert!(negatives > 1000, "most triples are negatives: {negatives}");
    for t in triples.iter().filter(|t| t.relevant) {
        let q = set.questions.iter().find(|q| q.text == t.question).unwrap_or_else(|| panic!("`{}` is not a C2 question", t.question));
        assert!(q.gold.contains(&t.card.id), "a relevant triple holds a gold card of {}", q.id);
    }
}

#[test]
fn abstention_questions_give_only_negatives() {
    let (_tmp, ctx47, store) = ctx(47, None);
    let set = c2_questions(&store, 800);
    let abstention: BTreeSet<&str> = set.questions.iter().filter(|q| q.category == Category::Abstention).map(|q| q.text.as_str()).collect();
    let triples = make_triples(&ctx47, 2000);
    let of_abstention: Vec<&Triple> = triples.iter().filter(|t| abstention.contains(t.question.as_str())).collect();
    assert!(!of_abstention.is_empty(), "abstention questions have negatives");
    assert!(of_abstention.iter().all(|t| !t.relevant), "no relevant triple for an abstention question");
}

#[test]
fn miss_and_pass_through_are_computed_at_each_threshold() {
    let asker = by_field(|field| prob(card_id(field)));
    let (_tmp, ctx47, _) = ctx(47, Some(asker));
    let triples = make_triples(&ctx47, 2000);
    let report = run(&ctx47).unwrap();
    let relevant: Vec<&Triple> = triples.iter().filter(|t| t.relevant).collect();
    let negatives: Vec<&Triple> = triples.iter().filter(|t| !t.relevant).collect();
    let mut questions: BTreeMap<&str, Vec<&Triple>> = BTreeMap::new();
    for t in &triples {
        questions.entry(t.question.as_str()).or_default().push(t);
    }
    for shape in SHAPES {
        for threshold in THRESHOLDS {
            let got = find(&report, shape, threshold);
            let missed = relevant.iter().filter(|t| f64::from(prob(&t.card.id)) < threshold).count();
            let passed = negatives.iter().filter(|t| f64::from(prob(&t.card.id)) >= threshold).count();
            assert_eq!((got.relevant, got.negatives), (relevant.len(), negatives.len()), "{shape:?} at {threshold}");
            assert!(near(got.miss, rate(missed, relevant.len())), "miss {} at {threshold}", got.miss);
            assert!(near(got.pass_through, rate(passed, negatives.len())), "pass-through {} at {threshold}", got.pass_through);
            let per_question: usize = questions.values().map(|ts| ts.iter().filter(|t| f64::from(prob(&t.card.id)) >= threshold).count()).sum();
            assert!(near(got.mean_passed, rate(per_question, questions.len())), "mean passed {} at {threshold}", got.mean_passed);
        }
    }
}

#[test]
fn both_shapes_are_measured() {
    let asker = by_field(|field| if field.starts_with("card: ") { 0.90 } else { 0.05 });
    let (_tmp, ctx47, _) = ctx(47, Some(asker));
    let report = run(&ctx47).unwrap();
    assert_eq!(report.rows.iter().filter(|r| r.source == "scripted").count(), 8, "four thresholds in each of two shapes");
    for threshold in THRESHOLDS {
        assert!(near(find(&report, SieveShape::Instructions, threshold).miss, 0.0), "the instructions shape passes every card at {threshold}");
        assert!(near(find(&report, SieveShape::Input, threshold).miss, 1.0), "the input shape passes none at {threshold}");
    }
}

#[test]
fn choice_picks_the_highest_threshold_within_half_a_percent() {
    let mut rows = table("s", SieveShape::Instructions, [0.0, 0.002, 0.004, 0.02]);
    rows.extend(table("s", SieveShape::Input, [0.001, 0.003, 0.006, 0.03]));
    rows.extend(table("t", SieveShape::Instructions, [0.0, 0.0, 0.004, 0.02]));
    rows.extend(table("t", SieveShape::Input, [0.0, 0.0, 0.001, 0.03]));
    let report = CalibReport { rows };
    assert_eq!(report.choice("s"), Some((SieveShape::Instructions, 0.30)), "0.004 is within 0.005 and 0.02 is not");
    assert_eq!(report.choice("t"), Some((SieveShape::Input, 0.30)), "both shapes qualify at 0.30 and the lower miss wins");
    assert_eq!(report.choice("missing"), None);
    assert!(report.gates_passed());
}

#[test]
fn no_qualifying_row_gives_no_choice() {
    let mut failing = table("a", SieveShape::Instructions, [0.01, 0.02, 0.03, 0.04]);
    failing.extend(table("a", SieveShape::Input, [0.006, 0.02, 0.03, 0.04]));
    let report = CalibReport { rows: failing.clone() };
    assert_eq!(report.choice("a"), None, "every miss is above 0.5%");
    assert!(!report.gates_passed());
    failing.extend(table("b", SieveShape::Instructions, [0.0, 0.0, 0.0, 0.0]));
    let mixed = CalibReport { rows: failing };
    assert_eq!(mixed.choice("b"), Some((SieveShape::Instructions, 0.50)));
    assert!(!mixed.gates_passed(), "every source needs a choice");
}

#[test]
fn render_names_the_adopted_shape() {
    let asker = by_field(|field| if field.starts_with("card: ") { 0.40 } else { 0.05 });
    let (_tmp, ctx47, _) = ctx(47, Some(asker));
    let report = run(&ctx47).unwrap();
    assert_eq!(report.choice("scripted"), Some((SieveShape::Instructions, 0.30)));
    let text = report.render();
    assert!(text.lines().any(|l| l.trim() == "adopt: instructions at 0.30"), "{text}");
}
