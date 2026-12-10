use std::sync::Arc;
use teff_gate::ask::Asker;
use teff_gate::evidence::{CheckRun, QualityFinding, ReviewEvidence};
use teff_gate::plan::TaskPlan;
use teff_gate::protocol::{Answer, Decoded};
use teff_gate::{Attempt, GateConfig, GateResult, GateVerdict, review_gate};

fn asker() -> Asker {
    Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|_| Answer { probabilities: vec![1.0], decoded: Decoded::Noul(true), checkpoint: "fixture".into(), cached: false })
            .collect()
    }))
}

fn run(ok: bool) -> CheckRun {
    CheckRun { command: "check".into(), ok, first_error: (!ok).then(|| "error: check".into()), tail: "result".into() }
}

fn evidence() -> ReviewEvidence {
    ReviewEvidence {
        task: TaskPlan {
            id: "T1".into(),
            title: "update component".into(),
            steps: vec!["update component".into()],
            write_set: vec!["src/new.rs".into()],
            verification: vec!["check".into()],
            requirements: vec!["a component".into()],
            ..Default::default()
        },
        typecheck: Some(run(true)),
        verification: vec![run(true)],
        lint: Some(run(true)),
        changed: vec!["src/new.rs".into()],
        diff_summary: "src/new.rs +1 -0".into(),
        sot: vec![],
        security: vec![],
        security_notes: vec![],
        quality: vec![],
        quality_notes: vec![],
    }
}

fn found(rule: &str, line: u32) -> QualityFinding {
    QualityFinding { rule: rule.into(), path: "src/new.rs".into(), line, message: format!("{rule} message") }
}

fn scored(ev: &ReviewEvidence) -> GateResult {
    review_gate(ev, &GateConfig::default(), Attempt::default(), &asker())
}

fn names(items: &[teff_gate::CheckOutcome]) -> Vec<String> {
    items.iter().map(|c| c.name.clone()).collect()
}

#[test]
fn findings_become_missing_entries_and_notes_only() {
    let mut ev = evidence();
    ev.quality.push(found("generic_name", 4));
    ev.quality.push(found("file_growth", 1));
    ev.quality_notes.push("quality: the code index is off; name checks skipped".into());
    let result = scored(&ev);
    let quality: Vec<_> = result.missing.iter().filter(|m| m.check.starts_with("quality: ")).collect();
    assert_eq!(quality.len(), 2);
    assert_eq!(quality[0].check, "quality: generic_name");
    assert_eq!(quality[0].detail, "src/new.rs:4 generic_name message");
    assert_eq!(quality[1].check, "quality: file_growth");
    assert!(result.notes.contains(&"quality: the code index is off; name checks skipped".to_string()));
    assert!(result.to_prompt_json().contains("quality: generic_name"), "the reviewer and implementor see it");
}

#[test]
fn findings_change_neither_the_verdict_nor_the_weight_nor_the_behaviour() {
    let plain = scored(&evidence());
    let mut ev = evidence();
    for line in 1..=5 {
        ev.quality.push(found("no_why", line));
    }
    let with = scored(&ev);
    assert_eq!(with.verdict, plain.verdict);
    assert_eq!(with.verdict, GateVerdict::Yes);
    assert_eq!(with.weight, plain.weight);
    assert_eq!(with.behaviour, plain.behaviour);
    assert_eq!(names(&with.hard), names(&plain.hard));
    assert_eq!(names(&with.soft), names(&plain.soft));
    assert!(with.hard.iter().chain(&with.soft).all(|c| !c.name.contains("quality")));
}

#[test]
fn a_hard_failure_still_fails_with_findings_present() {
    let mut ev = evidence();
    ev.typecheck = Some(run(false));
    ev.quality.push(found("ts_any", 2));
    let result = scored(&ev);
    assert_eq!(result.verdict, GateVerdict::No);
    assert!(result.hard.iter().any(|c| c.name == "typecheck" && !c.passed));
    assert_eq!(result.missing.iter().filter(|m| m.check == "quality: ts_any").count(), 1);
}

#[test]
fn no_findings_leave_the_review_output_unchanged() {
    let result = scored(&evidence());
    assert!(result.missing.is_empty() && result.notes.is_empty());
    assert_eq!(result.verdict, GateVerdict::Yes);
}
