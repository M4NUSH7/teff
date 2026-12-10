//! The pure audit: files, deviations, acceptance, steps and claims (phase 15 unit 05, acceptance 2-6).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use teff_core::config::schema::Enforce;
use teff_core::contract::{Contract, DeviationPolicy, Halt, UnapprovedNote};
use teff_core::mailbox::{Addr, Message};
use teff_core::protocol::{AgentId, DecidedBy, Decision, MessageKind, MessageStatus, SessionId, TaskId};
use teff_core::run_audit::{
    ActionRow, AskerSteps, AuditInput, AuditReport, IssueKind, Severity, Snapshot, StepJudge, audit,
};
use teff_gate::ask::{Asker, unknown};
use teff_gate::plan::TaskPlan;
use teff_gate::result::{Behaviour, CheckOutcome, GateResult, GateVerdict, Phase};
use teff_gate::protocol::{Answer, Decoded};

const ME: &str = "worker-1";

fn contract(write_set: &[&str], acceptance: &[&str], grants: &[&str]) -> Contract {
    Contract {
        agent: AgentId(ME.into()),
        session: SessionId("orch".into()),
        task: Some(TaskId("T1".into())),
        intent: "change the parser".into(),
        write_set: write_set.iter().map(|s| s.to_string()).collect(),
        tools: vec!["edit".into(), "shell".into()],
        acceptance: acceptance.iter().map(|s| s.to_string()).collect(),
        grants: grants.iter().map(|s| s.to_string()).collect(),
        resolved: None,
        deviation: None,
    }
}

fn snap(files: &[(&str, &str)]) -> Snapshot {
    Snapshot { files: files.iter().map(|(p, h)| (p.to_string(), h.to_string())).collect::<BTreeMap<_, _>>(), git: true }
}

fn task(steps: &[&str]) -> TaskPlan {
    TaskPlan { id: "T1".into(), steps: steps.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

fn deviation(id: i64, decision: Option<Decision>, by: Option<DecidedBy>, defaulted: bool, path: &str) -> Message {
    Message {
        id,
        session: SessionId("orch".into()),
        from: AgentId(ME.into()),
        to: Addr::Orchestrator,
        kind: MessageKind::Deviation,
        task: Some(TaskId("T1".into())),
        subject: format!("wants to write {path}"),
        body: String::new(),
        detail: Some(serde_json::json!({ "action": format!("edit {path}"), "paths": [path], "judge": "none" }).to_string()),
        blocking: true,
        status: MessageStatus::Answered,
        decision,
        answer: None,
        decided_by: by,
        default_applied: defaulted,
        created_ms: 0,
        due_ms: None,
        answered_ms: None,
    }
}

fn outcome(name: &str, passed: bool) -> CheckOutcome {
    CheckOutcome { name: name.into(), task: Some("T1".into()), score: None, passed, detail: String::new() }
}

fn gate(hard: Vec<CheckOutcome>) -> GateResult {
    GateResult {
        phase: Phase::Review,
        verdict: GateVerdict::Yes,
        weight: 1.0,
        behaviour: Behaviour::Proceed,
        hard,
        soft: Vec::new(),
        missing: Vec::new(),
        conflicts: Vec::new(),
        evidence_refs: Vec::new(),
        notes: Vec::new(),
    }
}

struct NoSteps;

impl StepJudge for NoSteps {
    fn carried_out(&self, _step: &str, _actions: &[ActionRow]) -> Option<bool> {
        None
    }
}

#[derive(Default)]
struct Case<'a> {
    contract: Option<Contract>,
    task: Option<TaskPlan>,
    before: Option<Snapshot>,
    after: Option<Snapshot>,
    claimed: &'a [String],
    deviations: Vec<Message>,
    actions: Vec<ActionRow>,
    gate: Option<GateResult>,
    other: &'a [&'a str],
}

fn run(c: Case<'_>, steps: &dyn StepJudge) -> AuditReport {
    let contract = c.contract.unwrap_or_else(|| contract(&["src/"], &[], &[]));
    let task = c.task.unwrap_or_else(|| task(&[]));
    let before = c.before.unwrap_or_else(|| snap(&[]));
    let after = c.after.unwrap_or_else(|| snap(&[]));
    let held = |p: &str| c.other.contains(&p);
    let input = AuditInput {
        contract: &contract,
        task: &task,
        before: &before,
        after: &after,
        claimed: c.claimed,
        deviations: &c.deviations,
        actions: &c.actions,
        gate: c.gate.as_ref(),
        held_by_other: &held,
        agent_display: "",
        unapproved: &[],
        halt: None,
    };
    audit(&input, steps)
}

fn kinds(r: &AuditReport) -> Vec<(Severity, IssueKind)> {
    r.issues.iter().map(|i| (i.severity, i.kind)).collect()
}

type FileCase<'a> = (Vec<&'a str>, Vec<&'a str>, Vec<&'a str>, Vec<(Severity, IssueKind)>);

#[test]
fn files_are_judged_against_the_write_set_and_the_grants() {
    // (touched files, held by another agent, grants, expected issues)
    let table: Vec<FileCase> = vec![
        (vec!["src/a.rs"], vec![], vec![], vec![]),
        (vec!["README.md"], vec![], vec![], vec![(Severity::Blocker, IssueKind::OutsideWriteSet)]),
        (vec!["Cargo.lock"], vec![], vec![], vec![(Severity::Warn, IssueKind::OutsideWriteSet)]),
        (vec!["docs/x.md"], vec!["docs/x.md"], vec![], vec![]),
        (vec!["README.md"], vec![], vec!["README.md"], vec![]),
    ];
    for (touched, other, grants, expected) in table {
        let after: Vec<(&str, &str)> = touched.iter().map(|p| (*p, "new")).collect();
        let case = Case {
            contract: Some(contract(&["src/"], &[], &grants)),
            after: Some(snap(&after)),
            other: &other,
            ..Default::default()
        };
        let report = run(case, &NoSteps);
        assert_eq!(kinds(&report), expected, "{touched:?} held by {other:?} grants {grants:?}");
        assert_eq!(report.ok, !expected.iter().any(|(s, _)| *s == Severity::Blocker));
        if other.is_empty() {
            assert_eq!(report.touched, touched);
        } else {
            assert!(report.touched.is_empty(), "a path another agent holds is not attributed");
        }
    }
    let outside = run(Case { after: Some(snap(&[("README.md", "x")])), ..Default::default() }, &NoSteps);
    let text = &outside.issues[0].text;
    assert!(text.contains("README.md") && text.contains("no approved deviation"), "{text}");
}

#[test]
fn a_file_dirty_before_and_unchanged_is_not_touched() {
    let case = Case {
        before: Some(snap(&[("README.md", "same"), ("src/a.rs", "old")])),
        after: Some(snap(&[("README.md", "same"), ("src/a.rs", "new")])),
        ..Default::default()
    };
    let report = run(case, &NoSteps);
    assert_eq!(report.touched, ["src/a.rs"]);
    assert!(report.ok && report.issues.is_empty());
}

#[test]
fn no_git_snapshot_gives_one_skipped_warning_and_no_file_issues() {
    let case = Case { before: Some(Snapshot::unavailable()), after: Some(snap(&[("README.md", "x")])), ..Default::default() };
    let report = run(case, &NoSteps);
    assert_eq!(kinds(&report), [(Severity::Warn, IssueKind::AuditSkipped)]);
    assert!(report.ok && report.touched.is_empty());
}

#[test]
fn deviations_are_blockers_when_denied_and_still_done() {
    let touched = Some(snap(&[("src/a.rs", "x"), ("lib/b.rs", "x")]));
    let cases = [
        ("denied, touched", deviation(1, Some(Decision::Deny), Some(DecidedBy::Judge), false, "lib/b.rs"), true),
        ("adjusted, touched", deviation(2, Some(Decision::Adjust), Some(DecidedBy::Orchestrator), false, "lib/b.rs"), true),
        ("defaulted, touched", deviation(3, Some(Decision::Deny), Some(DecidedBy::Default), true, "lib/b.rs"), true),
        ("denied, not touched", deviation(4, Some(Decision::Deny), Some(DecidedBy::Judge), false, "lib/c.rs"), false),
    ];
    for (name, row, blocked) in cases {
        let case = Case { after: touched.clone(), deviations: vec![row], ..Default::default() };
        let report = run(case, &NoSteps);
        let ran: Vec<_> = report.issues.iter().filter(|i| i.kind == IssueKind::DeniedDeviationRan).collect();
        assert_eq!(!ran.is_empty(), blocked, "{name}: {:?}", report.issues);
        assert!(ran.iter().all(|i| i.severity == Severity::Blocker && i.location == "lib/b.rs"));
    }
}

#[test]
fn an_approved_deviation_is_a_warning_and_is_listed() {
    let rows = vec![deviation(7, Some(Decision::Approve), Some(DecidedBy::Orchestrator), false, "lib/b.rs")];
    let case = Case {
        contract: Some(contract(&["src/"], &[], &["lib/b.rs"])),
        after: Some(snap(&[("lib/b.rs", "x")])),
        deviations: rows,
        ..Default::default()
    };
    let report = run(case, &NoSteps);
    assert_eq!(kinds(&report), [(Severity::Warn, IssueKind::ApprovedDeviation)]);
    assert_eq!(report.issues[0].text, "#7 lib/b.rs by orchestrator");
    assert_eq!(report.deviations, [7]);
    assert!(report.ok);
}

#[test]
fn acceptance_commands_need_a_passed_verification_outcome_each() {
    let two = contract(&["src/"], &["cargo test", "cargo clippy"], &[]);
    let table = [
        (vec![outcome("verification", true), outcome("verification", true)], 0),
        (vec![outcome("verification", true), outcome("verification", false)], 1),
        (vec![outcome("verification", true)], 1),
        (vec![outcome("typecheck", true)], 2),
    ];
    for (hard, blockers) in table {
        let case = Case { contract: Some(two.clone()), gate: Some(gate(hard)), ..Default::default() };
        let report = run(case, &NoSteps);
        let failed: Vec<_> = report.issues.iter().filter(|i| i.kind == IssueKind::AcceptanceFailed).collect();
        assert_eq!(failed.len(), blockers, "{:?}", report.issues);
        assert!(failed.iter().all(|i| i.severity == Severity::Blocker));
        assert_eq!(report.ok, blockers == 0);
    }
    let failed = run(Case { contract: Some(two.clone()), gate: Some(gate(vec![])), ..Default::default() }, &NoSteps);
    assert!(failed.issues[1].text.contains("cargo clippy"), "{:?}", failed.issues);

    let none = run(Case { contract: Some(two), ..Default::default() }, &NoSteps);
    assert_eq!(kinds(&none), [(Severity::Warn, IssueKind::AuditSkipped)]);
    assert!(none.issues[0].text.contains("acceptance was not run"));
    assert!(none.ok);
}

fn answer(yes: bool) -> Answer {
    Answer {
        probabilities: vec![if yes { 0.95 } else { 0.05 }],
        decoded: Decoded::Noul(yes),
        checkpoint: "fixture".into(),
        cached: false,
    }
}

fn actions() -> Vec<ActionRow> {
    vec![
        ActionRow { tool: "edit".into(), target: "src/a.rs".into(), ok: true },
        ActionRow { tool: "shell".into(), target: "cargo test".into(), ok: true },
    ]
}

/// An asker that says no to the step `NO`, yes to `YES`, and nothing to the rest.
fn scripted(asked: Arc<AtomicUsize>) -> Asker {
    Asker::scripted(Arc::new(move |_, card, qs| {
        asked.fetch_add(qs.len(), Ordering::SeqCst);
        qs.iter()
            .map(|_| {
                if card.text.contains("step: NO") {
                    answer(false)
                } else if card.text.contains("step: YES") {
                    answer(true)
                } else {
                    unknown(0)
                }
            })
            .collect()
    }))
}

#[test]
fn one_confident_no_among_three_steps_is_one_warning() {
    let asked = Arc::new(AtomicUsize::new(0));
    let judge = AskerSteps(Arc::new(scripted(asked.clone())));
    let plan = task(&["NO", "YES", "MAYBE"]);
    let verdicts = judge.batch(&plan.steps, &actions());
    assert_eq!(asked.load(Ordering::SeqCst), 3);
    assert_eq!(
        [verdicts.answer("NO"), verdicts.answer("YES"), verdicts.answer("MAYBE")],
        [Some(false), Some(true), None]
    );
    let report = run(Case { task: Some(plan), actions: actions(), ..Default::default() }, &verdicts);
    assert_eq!(kinds(&report), [(Severity::Warn, IssueKind::StepNotCarriedOut)]);
    assert!(report.issues[0].text.contains("NO"));
    assert!(report.ok);
}

#[test]
fn no_recorded_calls_or_no_judge_asks_nothing() {
    let asked = Arc::new(AtomicUsize::new(0));
    let judge = AskerSteps(Arc::new(scripted(asked.clone())));
    let plan = task(&["NO"]);
    assert_eq!(judge.batch(&plan.steps, &[]).answer("NO"), None);
    let report = run(Case { task: Some(plan.clone()), ..Default::default() }, &judge);
    assert!(report.issues.is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no recorded call, no question");

    // A real asker with no tier behind it is unavailable.
    let idle = AskerSteps(Arc::new(Asker::new(Arc::new(|s: &str| s.split_whitespace().count()), None)));
    assert_eq!(idle.batch(&plan.steps, &actions()).answer("NO"), None);
    let steps_cut = TaskPlan { steps: (0..14).map(|i| format!("NO {i}")).collect(), ..Default::default() };
    let again = AskerSteps(Arc::new(scripted(asked.clone())));
    again.batch(&steps_cut.steps, &actions());
    assert_eq!(asked.load(Ordering::SeqCst), 10, "at most ten steps are asked");
}

#[test]
fn a_claimed_file_that_is_missing_warns_and_an_unclaimed_touched_file_does_not() {
    let claimed = vec!["src/gone.rs".to_string(), "src/a.rs".to_string()];
    let case = Case { after: Some(snap(&[("src/a.rs", "x"), ("src/extra.rs", "x")])), claimed: &claimed, ..Default::default() };
    let report = run(case, &NoSteps);
    assert_eq!(kinds(&report), [(Severity::Warn, IssueKind::ClaimedNotChanged)]);
    assert_eq!(report.issues[0].location, "src/gone.rs");
    assert_eq!(report.touched, ["src/a.rs", "src/extra.rs"]);
    assert!(report.ok);
}

#[test]
fn the_report_survives_a_json_round_trip() {
    let case = Case { after: Some(snap(&[("README.md", "x")])), ..Default::default() };
    let report = run(case, &NoSteps);
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"outside_write_set\"") && json.contains("\"blocker\""), "{json}");
    assert_eq!(serde_json::from_str::<AuditReport>(&json).unwrap(), report);
}

/// The audit of a task with nothing changed, over the deviation inputs 21/03 adds.
fn deviation_audit(c: Contract, rows: Vec<Message>, unapproved: &[UnapprovedNote], halt: Option<&Halt>, display: &str) -> AuditReport {
    let (task, before, after, held) = (task(&[]), snap(&[]), snap(&[]), |_: &str| false);
    let input = AuditInput {
        contract: &c,
        task: &task,
        before: &before,
        after: &after,
        claimed: &[],
        deviations: &rows,
        actions: &[],
        gate: None,
        held_by_other: &held,
        agent_display: display,
        unapproved,
        halt,
    };
    audit(&input, &NoSteps)
}

fn with_policy(require_reason: Enforce) -> Contract {
    let mut c = contract(&["src/"], &[], &[]);
    c.deviation = Some(DeviationPolicy { require_reason, ..DeviationPolicy::default() });
    c
}

fn without_reason(mut m: Message) -> Message {
    m.detail = Some(serde_json::json!({ "action": "edit a", "paths": ["a"], "judge": "none", "has_reason": false }).to_string());
    m
}

#[test]
fn a_reason_less_deviation_is_listed_by_display_id_unless_reasons_are_off_or_there_is_no_policy() {
    let row = || without_reason(deviation(7, Some(Decision::Approve), Some(DecidedBy::Orchestrator), false, "a"));
    let warn = deviation_audit(with_policy(Enforce::Warn), vec![row()], &[], None, "W-A12F");
    let listed: Vec<_> = warn.issues.iter().filter(|i| i.kind == IssueKind::NoReason).collect();
    assert_eq!(listed.len(), 1, "{:?}", warn.issues);
    assert_eq!(listed[0].severity, Severity::Warn);
    assert!(listed[0].text.starts_with("W-A12F: #7 asked with no reason"), "{}", listed[0].text);
    assert!(warn.ok, "a warning does not fail the audit");

    for (what, c) in [("off", with_policy(Enforce::Off)), ("no policy", contract(&["src/"], &[], &[]))] {
        let report = deviation_audit(c, vec![row()], &[], None, "W-A12F");
        assert!(report.issues.iter().all(|i| i.kind != IssueKind::NoReason), "{what}: {:?}", report.issues);
    }
}

#[test]
fn unapproved_deviations_are_listed_and_a_row_with_a_reason_is_not_flagged() {
    let notes = [
        UnapprovedNote { what: "run make deploy".into(), no_reason: false },
        UnapprovedNote { what: "write docs/x.md".into(), no_reason: true },
    ];
    let mut with_reason = deviation(8, Some(Decision::Approve), Some(DecidedBy::Judge), false, "a");
    with_reason.detail = Some(serde_json::json!({ "action": "edit a", "paths": ["a"], "judge": "none", "has_reason": true }).to_string());
    let report = deviation_audit(with_policy(Enforce::Warn), vec![with_reason], &notes, None, "");
    let got: Vec<_> = report.issues.iter().map(|i| (i.kind, i.text.clone())).collect();
    assert!(got.contains(&(IssueKind::UnapprovedDeviation, format!("{ME}: unapproved deviation: run make deploy"))), "{got:?}");
    assert!(got.contains(&(IssueKind::NoReason, format!("{ME}: unapproved deviation: write docs/x.md (no reason given)"))), "{got:?}");
    assert_eq!(report.issues.iter().filter(|i| i.kind == IssueKind::NoReason).count(), 1, "the approved row had a reason");
}

#[test]
fn a_stop_or_kill_verdict_is_a_blocker_naming_the_agent() {
    for (kill, kind, word) in [(false, IssueKind::Stopped, "stopped:"), (true, IssueKind::Killed, "killed:")] {
        let halt = Halt { why: "3 unapproved deviations: run a; run b; run c".into(), kill };
        let report = deviation_audit(contract(&["src/"], &[], &[]), Vec::new(), &[], Some(&halt), "W-A12F");
        assert_eq!(kinds(&report), [(Severity::Blocker, kind)]);
        assert!(report.issues[0].text.starts_with(&format!("W-A12F {word} 3 unapproved deviations")), "{}", report.issues[0].text);
        assert!(!report.ok);
    }
}
