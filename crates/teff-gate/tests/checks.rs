use std::sync::Mutex;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use teff_gate::ask::{Asker, Use, unknown};
use teff_gate::evidence::*;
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
fn asker(p: f32) -> Asker {
    Asker::scripted(Arc::new(move |_, _, qs| {
        qs.iter().map(|_| answer(p)).collect()
    }))
}
fn task() -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "update component".into(),
        steps: vec!["update component".into()],
        write_set: vec!["src/new.rs".into()],
        verification: vec!["check".into()],
        requirements: vec!["a component".into()],
        ..Default::default()
    }
}
fn ev() -> PlanEvidence {
    PlanEvidence {
        request: "a component".into(),
        plan: Plan {
            decisions: Vec::new(),
            understanding: "a component".into(),
            tasks: vec![task()],
        },
        checks_configured: true,
        ..Default::default()
    }
}
fn gate(ev: &PlanEvidence, ask: &Asker) -> GateResult {
    plan_gate(ev, &GateConfig::default(), Attempt::default(), ask)
}
fn failed(r: &GateResult, name: &str) -> bool {
    r.hard.iter().any(|c| c.name == name && !c.passed)
}
fn soft(r: &GateResult, name: &str) -> Option<f32> {
    r.soft.iter().find(|c| c.name == name).unwrap().score
}

#[test]
fn missing_file_rejected_without_any_model_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        count.fetch_add(1, Ordering::SeqCst);
        qs.iter().map(|_| answer(1.0)).collect()
    }));
    let mut ev = ev();
    ev.plan.tasks[0].files = vec!["src/missing.rs".into()];
    let r = gate(&ev, &ask);
    assert_eq!(
        (r.verdict, r.behaviour),
        (GateVerdict::No, Behaviour::Replan)
    );
    assert!(failed(&r, "file_exists"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
#[test]
fn plan_hard_checks_pass_and_fail() {
    let mut ev = ev();
    let ask = asker(1.0);
    ev.plan.tasks[0].files = vec!["existing.rs".into(), "src/new.rs".into()];
    ev.files
        .insert("existing.rs".into(), Some(FileFacts::default()));
    ev.plan.tasks[0].symbols = vec!["known".into(), "searched".into()];
    ev.names.insert("known".into(), NameStatus::Found);
    ev.names.insert("searched".into(), NameStatus::Unindexed);
    assert_eq!(gate(&ev, &ask).verdict, GateVerdict::Yes);
    ev.names.insert("known".into(), NameStatus::Missing);
    let r = gate(&ev, &ask);
    assert!(!failed(&r, "name_exists"));
    assert!(r.soft.iter().any(|c| c.name == "name_exists" && !c.passed && c.detail == "name missing: known"));
    assert_eq!(r.verdict, GateVerdict::Yes);
    ev.names.insert("known".into(), NameStatus::Found);
    ev.plan.tasks[0].write_set.clear();
    assert!(failed(&gate(&ev, &ask), "write_set"));
    ev.plan.tasks[0].write_set = vec!["src/".into()];
    ev.plan.tasks[0].verification.clear();
    assert!(failed(&gate(&ev, &ask), "verification"));
    assert!(!teff_gate::plan::inside(
        "src/../../other.rs",
        &["src/".into()]
    ));
    assert!(!teff_gate::plan::inside("srcish/a.rs", &["src/".into()]));
    assert!(teff_gate::plan::inside("src/a.rs", &["src/".into()]));
}
#[test]
fn a_missing_name_alone_does_not_refuse_a_plan() {
    let mut ev = ev();
    ev.plan.tasks[0].symbols = vec!["sys".into()];
    ev.names.insert("sys".into(), NameStatus::Missing);
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes, "{r:?}");
    assert!(!failed(&r, "name_exists"), "{r:?}");
    assert_eq!(soft(&r, "name_exists"), Some(0.0));
    assert!(r.weight < 1.0, "{r:?}");
}

#[test]
fn a_git_check_passes_the_gate_without_a_repository() {
    let mut ev = ev();
    ev.plan.tasks[0].commands = vec!["git diff --stat greeting.py".into()];
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes, "{r:?}");
    assert!(!failed(&r, "verification"), "{r:?}");
}

#[test]
fn a_git_check_after_another_command_passes_the_gate_too() {
    let mut ev = ev();
    for command in [
        "python x.py && git status",
        "python x.py || git status",
        "python x.py; git status",
        "python x.py | git status",
    ] {
        ev.plan.tasks[0].commands = vec![command.into()];
        let r = gate(&ev, &asker(1.0));
        assert_eq!(r.verdict, GateVerdict::Yes, "{command}: {r:?}");
    }
}

#[test]
fn a_git_verification_is_not_refused_without_a_repository() {
    let mut ev = ev();
    ev.plan.tasks[0].verification = vec!["git diff --stat greeting.py".into(), "git status".into()];
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes, "{r:?}");
    assert!(!failed(&r, "verification"), "{r:?}");
}

#[test]
fn a_git_check_passes_in_a_repository() {
    let mut ev = ev();
    ev.plan.tasks[0].verification = vec!["git status".into()];
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert_eq!(
        r.hard.iter().filter(|c| c.name == "verification").count(),
        1
    );
}

#[test]
fn an_argument_named_git_passes() {
    let mut ev = ev();
    ev.plan.tasks[0].verification = vec!["python tool.py git".into()];
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert_eq!(
        r.hard.iter().filter(|c| c.name == "verification").count(),
        1
    );
}

#[test]
fn commands_stand_in_for_a_write_set() {
    let mut ev = ev();
    ev.plan.tasks[0].write_set.clear();
    ev.plan.tasks[0].commands = vec!["python gen.py".into()];
    let r = gate(&ev, &asker(1.0));
    assert!(!failed(&r, "write_set"));
    assert!(r.hard.iter().any(|c| c.name == "write_set" && c.passed));
}
#[test]
fn a_task_with_neither_write_set_nor_commands_is_refused() {
    let mut ev = ev();
    ev.plan.tasks[0].write_set.clear();
    ev.plan.tasks[0].commands = vec!["   ".into()];
    let r = gate(&ev, &asker(1.0));
    assert!(failed(&r, "write_set"));
    assert!(r.hard.iter().any(|c| {
        c.name == "write_set" && c.detail == "T1 needs a write_set or commands"
    }));
}
#[test]
fn the_scope_card_shows_commands_only_when_there_are_some() {
    let cards = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = cards.clone();
    let ask = Asker::scripted(Arc::new(move |use_, card, qs| {
        if matches!(use_, Use::Scope | Use::Coverage) {
            seen.lock().unwrap().push(card.text.clone());
        }
        qs.iter().map(|_| answer(0.9)).collect()
    }));
    let mut ev = ev();
    gate(&ev, &ask);
    ev.plan.tasks[0].write_set.clear();
    ev.plan.tasks[0].commands = vec!["python migrate.py --drop".into(), "make docs".into()];
    gate(&ev, &ask);
    let cards = cards.lock().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert_eq!(
        cards[0],
        "understanding: a component\nsteps: update component\nwrite_set size: 1\npaths: src/new.rs"
    );
    assert!(!cards[0].contains("commands"), "{}", cards[0]);
    assert!(
        cards[1].contains("commands: python migrate.py --drop; make docs"),
        "{}",
        cards[1]
    );
}

#[test]
fn the_gate_passes_each_listed_git_form_in_commands() {
    let mut ev = ev();
    for command in [
        "python x.py\ngit status",
        "(git status)",
        "FOO=1 git status",
        "python x.py & git status",
        "& git status",
        "git.exe status",
    ] {
        ev.plan.tasks[0].commands = vec![command.into()];
        let r = gate(&ev, &asker(1.0));
        assert_eq!(r.verdict, GateVerdict::Yes, "{command:?}: {r:?}");
        assert!(!failed(&r, "verification"), "{command:?}: {r:?}");
    }
}

#[test]
fn a_quoted_git_is_not_a_git_check() {
    let mut ev = ev();
    for command in [
        "python x.py \"a; git b\"",
        "python x.py 'a && git b'",
        "echo \"(git status)\"",
    ] {
        ev.plan.tasks[0].commands = vec![command.into()];
        let r = gate(&ev, &asker(1.0));
        assert_eq!(r.verdict, GateVerdict::Yes, "{command:?}: {r:?}");
    }
}

#[test]
fn a_plan_that_creates_a_repository_is_not_refused() {
    let mut ev = ev();
    let mut second = task();
    second.id = "T2".into();
    ev.plan.tasks[0].commands = vec!["git init".into()];
    second.verification = vec!["git status".into()];
    ev.plan.tasks.push(second);
    assert_eq!(gate(&ev, &asker(1.0)).verdict, GateVerdict::Yes);

    ev.plan.tasks.truncate(1);
    for command in [
        "git init && git status",
        "FOO=1 git clone https://x/y.git z; git log",
    ] {
        ev.plan.tasks[0].commands = vec![command.into()];
        let r = gate(&ev, &asker(1.0));
        assert_eq!(r.verdict, GateVerdict::Yes, "{command:?}: {r:?}");
    }
}

#[test]
fn a_git_command_in_commands_passes_the_gate() {
    let mut ev = ev();
    ev.plan.tasks[0].commands = vec!["git commit -am x".into()];
    let r = gate(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes, "{r:?}");
    assert!(!failed(&r, "verification"), "{r:?}");
    assert_eq!(gate(&ev, &asker(1.0)).verdict, GateVerdict::Yes);
}

#[test]
fn plan_soft_probabilities_unknowns_and_deterministic_scores() {
    let mut ev = ev();
    ev.plan.tasks[0].new_dependencies =
        vec!["dep@1.2".into(), "unversioned".into(), "new@1.0".into()];
    ev.lockfile.insert("dep".into(), Some("1.2".into()));
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|q| answer(if q.text.contains("proportionate") { 0.9 } else { 0.8 }))
            .collect()
    }));
    let r = gate(&ev, &ask);
    assert!((r.weight - 0.925).abs() < 0.00001);
    assert_eq!(soft(&r, "dep_version"), Some(1.0));
    assert_eq!(soft(&r, "coverage"), Some(0.8));
    assert_eq!(soft(&r, "scope"), Some(0.9));
    assert_eq!(soft(&r, "past_failure"), Some(1.0));
    ev.lockfile.insert("dep".into(), Some("2.0".into()));
    ev.failures.insert("T1".into(), vec!["failed here".into()]);
    let r = gate(&ev, &asker(0.1));
    assert_eq!(soft(&r, "dep_version"), Some(0.0));
    assert_eq!(soft(&r, "past_failure"), Some(0.0));
    assert!(r.missing.iter().any(|m| m.check == "dep_version"));
    assert!(!r.missing.iter().any(|m| m.check == "coverage"));
    let ask = Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| unknown(0)).collect()));
    let r = gate(&ev, &ask);
    assert_eq!(r.weight, 0.0);
    assert_eq!(soft(&r, "coverage"), None);
    assert!(
        r.missing
            .iter()
            .any(|m| m.detail.starts_with("judge unsure:"))
    );
}
#[test]
fn conflicts_never_veto_on_the_judge_alone() {
    for (p, kind, overlap, severity) in [
        (0.9, "decision", true, Severity::High),
        (0.85, "convention", true, Severity::High),
        (0.84, "decision", true, Severity::Medium),
        (0.99, "decision", false, Severity::Medium),
        (0.99, "note", true, Severity::Medium),
    ] {
        let mut ev = ev();
        ev.memories.insert(
            "T1".into(),
            vec![MemoryRef {
                id: "D1".into(),
                content: "keep it".into(),
                kind: kind.into(),
                tags: vec!["UI".into()],
            }],
        );
        ev.task_tags.insert(
            "T1".into(),
            if overlap { vec!["UI".into()] } else { vec![] },
        );
        let r = gate(&ev, &asker(p));
        assert_eq!(r.conflicts[0].severity, severity);
        assert_eq!(
            r.verdict,
            if severity == Severity::High {
                GateVerdict::No
            } else {
                GateVerdict::Yes
            }
        );
        if severity == Severity::High {
            assert!(!r.soft.iter().any(|c| c.name == "coverage"));
        } else {
            assert!((soft(&r, "memory_conflict").unwrap() - (1.0 - p)).abs() < 0.00001);
        }
    }
    let mut ev = ev();
    ev.memories.insert(
        "T1".into(),
        vec![MemoryRef {
            id: "D1".into(),
            content: "keep it".into(),
            kind: "decision".into(),
            tags: vec![],
        }],
    );
    let ask = Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| unknown(0)).collect()));
    let r = gate(&ev, &ask);
    assert_eq!(r.conflicts[0].severity, Severity::Low);
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert!(gate(&ev, &asker(0.01)).conflicts.is_empty());
}
fn action() -> ActionEvidence {
    ActionEvidence {
        task: Some("T1".into()),
        path: "src/a.rs".into(),
        applies: true,
        inside_write_set: true,
        lease_held: true,
        sot: vec![],
        lines_changed: 20,
        planned_lines: Some(10),
    }
}
#[test]
fn every_action_veto_and_size_boundary() {
    let r = action_gate(&action());
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert_eq!(r.weight, 1.0);
    for name in ["edit_applies", "write_set", "lease", "sot"] {
        let mut ev = action();
        match name {
            "edit_applies" => ev.applies = false,
            "write_set" => ev.inside_write_set = false,
            "lease" => ev.lease_held = false,
            _ => ev.sot.push("inactive keyword".into()),
        };
        let r = action_gate(&ev);
        assert!(failed(&r, name));
        assert_eq!(r.verdict, GateVerdict::No);
    }
    let mut ev = action();
    ev.lines_changed = 21;
    assert_eq!(action_gate(&ev).weight, 0.0);
    ev.planned_lines = None;
    let r = action_gate(&ev);
    assert_eq!(r.weight, 1.0);
    assert!(r.notes.contains(&"no soft checks".into()));
}

#[test]
fn passing_deterministic_checks_do_not_store_failure_details() {
    let stored = serde_json::to_string(&action_gate(&action()).hard).unwrap();
    assert!(!stored.contains("outside write_set"));
    let checks: Vec<CheckOutcome> = serde_json::from_str(&stored).unwrap();
    assert!(checks.iter().all(|c| c.passed && c.detail.is_empty()));
    let mut ev = action();
    ev.inside_write_set = false;
    assert!(
        action_gate(&ev).hard.iter().any(|c| {
            c.name == "write_set" && !c.passed && c.detail.contains("outside write_set")
        })
    );
}

#[test]
fn missing_excludes_hard_failures_and_decoded_false_answers() {
    let mut action = action();
    action.inside_write_set = false;
    assert!(action_gate(&action).missing.is_empty());
    assert!(gate(&ev(), &asker(0.1)).missing.is_empty());
    assert!(
        review_gate(
            &review(),
            &GateConfig::default(),
            Attempt::default(),
            &asker(0.1)
        )
        .missing
        .is_empty()
    );
}

#[test]
fn missing_lists_unknown_answers_with_the_question() {
    let ask = Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| unknown(0)).collect()));
    let plan = gate(&ev(), &ask);
    assert_eq!(plan.missing.len(), 2);
    assert!(plan.missing.iter().any(|m| m.check == "coverage"));
    assert!(plan.missing.iter().any(|m| m.check == "scope"));
    let review = review_gate(&review(), &GateConfig::default(), Attempt::default(), &ask);
    assert_eq!(review.missing.len(), 1);
    assert_eq!(review.missing[0].check, "requirement");
    assert!(
        plan.missing
            .iter()
            .chain(&review.missing)
            .all(|m| m.detail.starts_with("judge unsure: ") && m.detail.len() > 14)
    );
}

#[test]
fn missing_lists_every_unmet_deterministic_soft_check() {
    let mut plan = ev();
    plan.plan.tasks[0].new_dependencies.push("dep@1".into());
    plan.lockfile.insert("dep".into(), Some("2".into()));
    plan.failures
        .insert("T1".into(), vec!["earlier failure".into()]);
    let result = gate(&plan, &asker(1.0));
    assert_eq!(
        result
            .missing
            .iter()
            .map(|m| m.check.as_str())
            .collect::<Vec<_>>(),
        ["dep_version", "past_failure"]
    );
    let mut action = action();
    action.lines_changed = 21;
    let result = action_gate(&action);
    assert_eq!(result.missing.len(), 1);
    assert_eq!(result.missing[0].check, "change_size");
    let mut review = review();
    review.lint = Some(run(false));
    review.changed.push("outside.rs".into());
    let result = review_gate(
        &review,
        &GateConfig::default(),
        Attempt::default(),
        &asker(1.0),
    );
    assert_eq!(
        result
            .missing
            .iter()
            .map(|m| m.check.as_str())
            .collect::<Vec<_>>(),
        ["lint", "unrelated_files"]
    );
    assert!(result.missing.iter().all(|m| !m.detail.is_empty()));
}
fn run(ok: bool) -> CheckRun {
    CheckRun {
        command: "check".into(),
        ok,
        first_error: (!ok).then(|| "error: check".into()),
        tail: "result".into(),
    }
}
fn review() -> ReviewEvidence {
    ReviewEvidence {
        task: task(),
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
fn finding(rule: &str, severity: &str, line: u32) -> SecurityFinding {
    SecurityFinding {
        rule: rule.into(),
        severity: severity.into(),
        path: "src/new.rs".into(),
        line,
        message: format!("{rule} message"),
    }
}
fn scored(ev: &ReviewEvidence) -> GateResult {
    review_gate(ev, &GateConfig::default(), Attempt::default(), &asker(1.0))
}
#[test]
fn security_error_is_a_failed_hard_outcome_and_fails_the_verdict() {
    let mut ev = review();
    ev.security.push(finding("py-eval-exec", "error", 7));
    let result = scored(&ev);
    let hard: Vec<_> = result.hard.iter().filter(|c| c.name == "security").collect();
    assert_eq!(hard.len(), 1);
    assert!(!hard[0].passed);
    assert_eq!(hard[0].detail, "py-eval-exec src/new.rs:7 py-eval-exec message");
    assert_eq!(result.verdict, GateVerdict::No);
    assert!(result.missing.iter().all(|m| m.check != "security"));
}
#[test]
fn security_warning_is_a_missing_item_and_info_is_ignored() {
    let mut ev = review();
    ev.security.push(finding("rs-unsafe-block", "warning", 3));
    ev.security.push(finding("some-info", "info", 4));
    ev.security_notes.push("gitleaks: absent".into());
    let result = scored(&ev);
    assert_eq!(result.verdict, GateVerdict::Yes);
    assert!(result.hard.iter().all(|c| !c.name.starts_with("security")));
    let security: Vec<_> = result.missing.iter().filter(|m| m.check == "security").collect();
    assert_eq!(security.len(), 1);
    assert_eq!(security[0].detail, "rs-unsafe-block src/new.rs:3 rs-unsafe-block message");
    assert!(result.notes.contains(&"gitleaks: absent".to_string()));
}
#[test]
fn no_security_findings_leave_the_review_output_unchanged() {
    let result = scored(&review());
    let names = |items: &[CheckOutcome]| items.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&result.hard), ["typecheck", "verification"]);
    assert_eq!(names(&result.soft), ["lint", "unrelated_files", "requirement"]);
    assert!(result.missing.is_empty() && result.notes.is_empty());
    assert_eq!(result.verdict, GateVerdict::Yes);
    assert_eq!(result.weight, 1.0);
}
#[test]
fn twelve_security_errors_collapse_to_ten_and_a_summary() {
    let mut ev = review();
    for line in 1..=12 {
        ev.security.push(finding("js-eval", "error", line));
    }
    for line in 1..=12 {
        ev.security.push(finding("js-weak-crypto", "warning", line));
    }
    let result = scored(&ev);
    assert_eq!(result.hard.iter().filter(|c| c.name == "security").count(), 10);
    assert_eq!(result.hard.iter().filter(|c| c.name == "security: 2 more errors").count(), 1);
    assert!(result.hard.iter().filter(|c| c.name.starts_with("security")).all(|c| !c.passed));
    assert_eq!(result.missing.iter().filter(|m| m.check == "security").count(), 11);
    assert!(result.missing.iter().any(|m| m.detail == "2 more warnings"));
}
#[test]
fn review_checks_cover_success_failure_and_unknown() {
    let cfg = GateConfig::default();
    let at = Attempt::default();
    let mut ev = review();
    let score = |ev: &ReviewEvidence, ask: &Asker| review_gate(ev, &cfg, at, ask);
    assert_eq!(score(&ev, &asker(1.0)).weight, 1.0);
    ev.typecheck = Some(run(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let n = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, _| {
        n.fetch_add(1, Ordering::SeqCst);
        vec![]
    }));
    assert!(failed(&score(&ev, &ask), "typecheck"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    ev.typecheck = Some(run(true));
    ev.verification[0].ok = false;
    assert!(failed(&score(&ev, &asker(1.0)), "verification"));
    ev.verification.clear();
    assert!(failed(&score(&ev, &asker(1.0)), "verification"));
    ev.verification = vec![run(true)];
    ev.lint = Some(run(false));
    ev.changed.push("unrelated.rs".into());
    let r = score(&ev, &asker(0.1));
    assert_eq!(soft(&r, "lint"), Some(0.0));
    assert_eq!(soft(&r, "unrelated_files"), Some(0.0));
    assert_eq!(soft(&r, "requirement"), Some(0.1));
    let r = score(&ev, &Asker::new(Arc::new(|s| s.len()), None));
    assert_eq!(soft(&r, "requirement"), None);
    ev.task.verification.clear();
    ev.verification.clear();
    ev.typecheck = None;
    ev.lint = None;
    let r = score(&ev, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert!(r.hard.is_empty());
    assert!(
        r.notes
            .iter()
            .any(|n| n.starts_with("no checks configured"))
    );
}
#[test]
fn bands_and_caps_all_branches_and_prompt_shape() {
    let cfg = GateConfig::default();
    for (verdict, weight, fill, replan, want) in [
        (GateVerdict::Yes, 0.85, 2, 2, Behaviour::Proceed),
        (GateVerdict::Yes, 0.75, 0, 0, Behaviour::FillGaps),
        (GateVerdict::Yes, 0.75, 2, 0, Behaviour::Replan),
        (GateVerdict::Yes, 0.75, 2, 2, Behaviour::Escalate),
        (GateVerdict::Yes, 0.74, 0, 0, Behaviour::Replan),
        (GateVerdict::Yes, 0.74, 0, 2, Behaviour::Escalate),
        (GateVerdict::No, 1.0, 0, 0, Behaviour::Replan),
        (GateVerdict::No, 1.0, 0, 2, Behaviour::Escalate),
    ] {
        assert_eq!(
            behaviour(
                verdict,
                weight,
                &cfg,
                Attempt {
                    fill_rounds: fill,
                    replans: replan
                }
            ),
            want
        );
    }
    let r = gate(&ev(), &asker(1.0));
    let text = r.to_prompt_json();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 5);
    assert_eq!(value["verdict"], "yes");
    assert_eq!(value["confidence"], 1.0);
    assert!(!text.contains('\n'));
}

#[test]
fn large_coverage_and_conflict_sets_split_at_the_question_and_card_budgets() {
    let counts = Arc::new(Mutex::new((0, 0)));
    let got = counts.clone();
    let ask = Asker::scripted(Arc::new(move |use_, card, qs| {
        assert!(qs.len() <= 12);
        assert!(card.text.split_whitespace().count() <= 800);
        let mut counts = got.lock().unwrap();
        match use_ {
            Use::Contradiction => counts.0 += qs.len(),
            Use::Coverage => counts.1 += qs.len(),
            _ => {}
        }
        qs.iter()
            .map(|_| answer(if use_ == Use::Contradiction { 0.0 } else { 1.0 }))
            .collect()
    }));
    let mut ev = ev();
    ev.plan.tasks[0].requirements = (0..15).map(|i| format!("requirement {i}")).collect();
    ev.plan.tasks[0].steps = (0..5).map(|i| format!("step {i}")).collect();
    ev.memories.insert(
        "T1".into(),
        (0..3)
            .map(|i| MemoryRef {
                id: i.to_string(),
                content: "stored fact".into(),
                kind: "decision".into(),
                tags: vec![],
            })
            .collect(),
    );
    let r = gate(&ev, &ask);
    assert!((r.weight - 1.0 / 17.0).abs() < 0.00001);
    assert_eq!(*counts.lock().unwrap(), (12, 0));
    assert_eq!(r.missing.len(), 19);
    assert!(
        r.notes
            .contains(&"question budget: 19 questions dropped".into())
    );
}

#[test]
fn question_budget_spans_checks_tasks_and_resets_for_each_gate_call() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let calls = seen.clone();
    let ask = Asker::scripted(Arc::new(move |use_, _, qs| {
        calls
            .lock()
            .unwrap()
            .extend(qs.iter().map(|q| (use_, q.text.clone())));
        qs.iter()
            .map(|_| answer(if use_ == Use::Contradiction { 0.0 } else { 1.0 }))
            .collect()
    }));
    let mut plan = ev();
    plan.plan.tasks[0].requirements = (0..5).map(|i| format!("first {i}")).collect();
    let mut second = plan.plan.tasks[0].clone();
    second.id = "T2".into();
    second.requirements = (0..5).map(|i| format!("second {i}")).collect();
    plan.plan.tasks.push(second);
    plan.memories.insert(
        "T1".into(),
        (0..2)
            .map(|i| MemoryRef {
                id: format!("D{i}"),
                content: "stored fact".into(),
                kind: "decision".into(),
                tags: vec![],
            })
            .collect(),
    );
    let result = gate(&plan, &ask);
    let asked = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(asked.len(), 12);
    assert!(asked[..2].iter().all(|(u, _)| *u == Use::Contradiction));
    // Scope and coverage share one request per task (ADR 0025): the scope question leads each task.
    assert!(asked[2..].iter().all(|(u, _)| *u == Use::Coverage));
    assert!(asked[2].1.contains("proportionate") && asked[8].1.contains("proportionate"));
    assert!(asked[11].1.contains("second 2"));
    assert_eq!(result.missing.len(), 2);
    assert!(
        result
            .missing
            .iter()
            .any(|m| m.check == "coverage" && m.detail.contains("second 4"))
    );
    assert!(result.missing.iter().any(|m| m.check == "coverage" && m.detail.contains("second 3")));
    assert!(!result.missing.iter().any(|m| m.check == "scope"));
    assert!(
        result
            .notes
            .contains(&"question budget: 2 questions dropped".into())
    );

    for n in [0_usize, 11, 12, 13, 25] {
        let mut evidence = review();
        evidence.task.requirements = (0..n).map(|i| format!("review {i}")).collect();
        let result = review_gate(&evidence, &GateConfig::default(), Attempt::default(), &ask);
        let asked = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(asked.len(), n.min(12));
        assert!(asked.iter().all(|(u, _)| *u == Use::Requirement));
        assert_eq!(result.missing.len(), n.saturating_sub(12));
        for (i, missing) in result.missing.iter().enumerate() {
            assert_eq!(missing.check, "requirement");
            assert!(missing.detail.contains(&format!("review {}?", i + 12)));
        }
    }
}

fn two_tasks(first_after: &[&str], second_after: &[&str]) -> PlanEvidence {
    let mut ev = ev();
    let mut second = task();
    second.id = "T2".into();
    second.write_set = vec!["src/other.rs".into()];
    ev.plan.tasks[0].after = first_after.iter().map(|s| s.to_string()).collect();
    second.after = second_after.iter().map(|s| s.to_string()).collect();
    ev.plan.tasks.push(second);
    ev
}

#[test]
fn an_after_id_that_names_no_task_is_a_hard_failure() {
    let r = gate(&two_tasks(&[], &["T9"]), &asker(1.0));
    assert!(failed(&r, "after"));
    assert!(r.hard.iter().any(|c| c.name == "after" && c.detail == "T2 names unknown task T9 in after"));
    assert_eq!(r.verdict, GateVerdict::No);
}

#[test]
fn an_after_cycle_is_a_hard_failure() {
    let r = gate(&two_tasks(&["T2"], &["T1"]), &asker(1.0));
    assert!(failed(&r, "after"));
    assert!(r.hard.iter().any(|c| c.name == "after" && c.detail.starts_with("tasks form a cycle through after: T")));
    let own = gate(&two_tasks(&["T1"], &[]), &asker(1.0));
    assert!(failed(&own, "after"));
}

#[test]
fn a_valid_after_chain_passes_and_a_plan_without_after_adds_no_check() {
    let r = gate(&two_tasks(&[], &["T1"]), &asker(1.0));
    assert!(!failed(&r, "after"));
    assert!(r.hard.iter().any(|c| c.name == "after" && c.passed));
    let plain = gate(&two_tasks(&[], &[]), &asker(1.0));
    assert!(plain.hard.iter().all(|c| c.name != "after"));
}

#[test]
fn layers_group_tasks_by_their_deepest_after() {
    let mut ev = two_tasks(&[], &["T1"]);
    let mut third = task();
    third.id = "T3".into();
    ev.plan.tasks.push(third);
    assert_eq!(teff_gate::plan::layers(&ev.plan).unwrap(), vec![vec![0, 2], vec![1]]);
}

#[test]
fn an_unresolved_claim_is_a_hard_failure_naming_the_item_without_a_model_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        count.fetch_add(1, Ordering::SeqCst);
        qs.iter().map(|_| answer(1.0)).collect()
    }));
    let mut ev = ev();
    ev.claims.insert("adr:0033".into(), ClaimStatus::Resolved);
    ev.claims.insert("commit:deadbee1".into(), ClaimStatus::Missing);
    let r = gate(&ev, &ask);
    assert_eq!((r.verdict, r.behaviour), (GateVerdict::No, Behaviour::Replan));
    let bad: Vec<_> = r.hard.iter().filter(|c| c.name == "claim_resolves" && !c.passed).collect();
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].detail, "unresolved claim: commit:deadbee1");
    assert!(r.hard.iter().any(|c| c.name == "claim_resolves" && c.passed));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn resolved_claims_pass_and_a_plan_citing_nothing_adds_no_claim_check() {
    let mut cited = ev();
    cited.claims.insert("mem:0123abcd".into(), ClaimStatus::Resolved);
    let r = gate(&cited, &asker(1.0));
    assert_eq!(r.verdict, GateVerdict::Yes);
    assert!(!failed(&r, "claim_resolves"));
    assert!(gate(&ev(), &asker(1.0)).hard.iter().all(|c| c.name != "claim_resolves"));
}
