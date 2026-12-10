use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use teff_gate::ask::Asker;
use teff_gate::evidence::{PlanEvidence, ReviewEvidence};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::*;
use teff_gate::protocol::{Answer, Decoded};

fn answer(p: f32) -> Answer {
    Answer {
        probabilities: vec![p],
        decoded: Decoded::Noul(p > 0.5),
        checkpoint: "fixture".into(),
        cached: false,
    }
}
fn task(requirements: &[&str]) -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "update component".into(),
        steps: vec!["update component".into()],
        write_set: vec!["src/new.rs".into()],
        requirements: requirements.iter().map(|r| r.to_string()).collect(),
        ..Default::default()
    }
}
fn review(requirements: &[&str]) -> ReviewEvidence {
    ReviewEvidence {
        task: task(requirements),
        typecheck: None,
        verification: vec![],
        lint: None,
        changed: vec!["src/new.rs".into()],
        diff_summary: "src/new.rs +1 -0".into(),
        sot: vec![],
        security: vec![],
        security_notes: vec![],
        quality: vec![],
        quality_notes: vec![],
    }
}
fn plan(requirements: &[&str]) -> PlanEvidence {
    let mut task = task(requirements);
    task.verification = vec!["cargo test".into()];
    PlanEvidence {
        request: "a component".into(),
        plan: Plan {
            decisions: Vec::new(),
            understanding: "a component".into(),
            tasks: vec![task],
        },
        checks_configured: true,
        ..Default::default()
    }
}
// A scripted asker that counts the cards it is sent and answers yes, no, yes, then yes.
fn counting() -> (Asker, Arc<AtomicUsize>) {
    let cards = Arc::new(AtomicUsize::new(0));
    let count = cards.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        count.fetch_add(1, Ordering::SeqCst);
        qs.iter()
            .enumerate()
            .map(|(i, _)| answer(if i == 1 { 0.0 } else { 1.0 }))
            .collect()
    }));
    (ask, cards)
}

#[test]
fn three_requirements_use_one_card() {
    let (ask, cards) = counting();
    let ev = review(&["a", "b", "c"]);
    review_gate(&ev, &GateConfig::default(), Attempt::default(), &ask);
    assert_eq!(cards.load(Ordering::SeqCst), 1);
}

#[test]
fn coverage_and_scope_share_a_card() {
    let (ask, cards) = counting();
    let ev = plan(&["a", "b"]);
    let r = plan_gate(&ev, &GateConfig::default(), Attempt::default(), &ask);
    assert_eq!(cards.load(Ordering::SeqCst), 1);
    let kinds: Vec<_> = r
        .soft
        .iter()
        .filter(|c| c.name == "coverage" || c.name == "scope")
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(kinds, ["coverage", "coverage", "scope"]);
}

#[test]
fn answers_still_map_to_each_requirement() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let ask = Asker::scripted(Arc::new(move |_, card, qs| {
        log.lock().unwrap().push((card.text.clone(), qs.len()));
        [1.0, 0.0, 1.0].iter().map(|p| answer(*p)).collect()
    }));
    let ev = review(&["a", "b", "c"]);
    let r = review_gate(&ev, &GateConfig::default(), Attempt::default(), &ask);
    let rows: Vec<_> = r.soft.iter().filter(|c| c.name == "requirement").collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter().map(|c| c.passed).collect::<Vec<_>>(),
        [true, false, true]
    );
    assert_eq!(
        rows.iter().map(|c| c.score).collect::<Vec<_>>(),
        [Some(1.0), Some(0.0), Some(1.0)]
    );
    assert!(rows[1].detail.contains("requirement 2 met: b"), "{}", rows[1].detail);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, 3);
    assert!(seen[0].0.contains("1. a") && seen[0].0.contains("3. c"), "{}", seen[0].0);
}
