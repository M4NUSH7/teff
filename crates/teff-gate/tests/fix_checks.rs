use std::sync::Arc;
use teff_gate::ask::{Asker, unknown};
use teff_gate::evidence::{ActionEvidence, PlanEvidence};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateConfig, GateVerdict, action_gate, plan_gate};
use teff_gate::protocol::{Answer, Decoded};

fn evidence() -> PlanEvidence {
    PlanEvidence {
        plan: Plan {
            decisions: Vec::new(),
            understanding: "edit".into(),
            tasks: vec![TaskPlan {
                id: "T1".into(),
                write_set: vec!["a.txt".into()],
                verification: vec!["check".into()],
                requirements: vec!["requirement".into()],
                ..Default::default()
            }],
        },
        ..Default::default()
    }
}
fn ask(answer: Answer) -> Asker {
    Asker::scripted(Arc::new(move |_, _, qs| {
        qs.iter().map(|_| answer.clone()).collect()
    }))
}
#[test]
fn passed_deterministic_checks_have_no_failure_detail() {
    let r = action_gate(&ActionEvidence {
        task: None,
        path: "a.txt".into(),
        applies: true,
        inside_write_set: true,
        lease_held: true,
        sot: vec![],
        lines_changed: 1,
        planned_lines: None,
    });
    assert!(r.hard.iter().all(|c| c.passed && c.detail.is_empty()));
    assert!(
        !r.hard
            .iter()
            .find(|c| c.name == "write_set")
            .unwrap()
            .detail
            .contains("outside write_set")
    );
}
#[test]
fn missing_excludes_hard_failures() {
    let mut ev = evidence();
    ev.plan.tasks[0].files.push("missing.rs".into());
    let r = plan_gate(
        &ev,
        &GateConfig::default(),
        Attempt::default(),
        &ask(unknown(0)),
    );
    assert_eq!(r.verdict, GateVerdict::No);
    assert!(r.hard.iter().any(|c| !c.passed));
    assert!(r.missing.is_empty());
}
#[test]
fn missing_excludes_decoded_false_answers_but_keeps_their_scores() {
    let r = plan_gate(
        &evidence(),
        &GateConfig::default(),
        Attempt::default(),
        &ask(Answer {
            probabilities: vec![0.1],
            decoded: Decoded::Noul(false),
            checkpoint: "fixture".into(),
            cached: false,
        }),
    );
    assert!(r.missing.is_empty());
    assert!(
        r.soft
            .iter()
            .any(|c| c.name == "coverage" && !c.passed && c.score == Some(0.1))
    );
}
#[test]
fn missing_includes_unknowns_and_unmet_deterministic_soft_checks_only() {
    let mut ev = evidence();
    ev.failures.insert("T1".into(), vec!["past failure".into()]);
    let r = plan_gate(
        &ev,
        &GateConfig::default(),
        Attempt::default(),
        &ask(unknown(0)),
    );
    assert_eq!(r.missing.len(), 3);
    assert!(r.missing.iter().any(|m| m.check == "past_failure"));
    assert!(
        r.missing
            .iter()
            .filter(|m| m.check != "past_failure")
            .all(|m| m.detail.starts_with("judge unsure: "))
    );
}
