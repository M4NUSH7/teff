//! Routing and difficulty (plan 7): the boundary cases, each static signal, the judge score, the
//! task-level confidence and the task list of the `plan` tool.

use std::sync::Arc;

use serde_json::json;
use teff_core::config::{Difficulty, WorkflowRouting};
use teff_core::plan_gate::TasksExt;
use teff_core::protocol::Role;
use teff_core::workflow::{DifficultyCx, Tasks, confidence, judge_difficulty, parse_tasks, route, static_difficulty};
use teff_gate::ask::{Asker, Use};
use teff_gate::plan::TaskPlan;
use teff_gate::result::{Behaviour, CheckOutcome, GateResult, GateVerdict, Phase};
use teff_gate::protocol::{Answer, Decoded};

fn routing() -> WorkflowRouting {
    WorkflowRouting { worker_min_confidence: 0.85, worker_max_difficulty: 0.5 }
}

#[test]
fn route_sends_exactly_the_boundary_values_to_the_implementor() {
    let r = routing();
    assert_eq!(route(0.86, 0.49, &r), Role::Worker);
    assert_eq!(route(0.85, 0.2, &r), Role::Implementor, "confidence equal to the minimum");
    assert_eq!(route(0.95, 0.5, &r), Role::Implementor, "difficulty equal to the maximum");
    assert_eq!(route(0.84, 0.1, &r), Role::Implementor);
    assert_eq!(route(0.95, 0.51, &r), Role::Implementor);
    assert_eq!(route(1.0, 0.0, &r), Role::Worker);
}

#[test]
fn route_follows_the_configured_thresholds() {
    let r = WorkflowRouting { worker_min_confidence: 0.5, worker_max_difficulty: 0.9 };
    assert_eq!(route(0.6, 0.8, &r), Role::Worker);
    assert_eq!(route(0.5, 0.8, &r), Role::Implementor);
}

fn weights(only: &str) -> Difficulty {
    let mut w = Difficulty {
        files: 0.0,
        lines: 0.0,
        importers: 0.0,
        new_dependency: 0.0,
        risk_path: 0.0,
        prior_failure: 0.0,
        ..Difficulty::default()
    };
    match only {
        "files" => w.files = 1.0,
        "lines" => w.lines = 1.0,
        "importers" => w.importers = 1.0,
        "new_dependency" => w.new_dependency = 1.0,
        "risk_path" => w.risk_path = 1.0,
        "prior_failure" => w.prior_failure = 1.0,
        _ => {}
    }
    w
}

fn task(write_set: &[&str]) -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "change".into(),
        write_set: write_set.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn score(w: &Difficulty, t: &TaskPlan, importers: usize, failed: bool) -> f32 {
    let imp = move |_: &str| importers;
    let prior = move |_: &str| failed;
    static_difficulty(t, &DifficultyCx { weights: w, importers: &imp, prior_failure: &prior }).0
}

#[test]
fn each_static_signal_is_scaled_and_weighted() {
    let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
    let five = task(&["a", "b", "c", "d", "e"]);
    assert!(close(score(&weights("files"), &five, 0, false), 0.5));
    let many: Vec<String> = (0..25).map(|i| format!("f{i}")).collect();
    let big = TaskPlan { write_set: many, ..task(&[]) };
    assert!(close(score(&weights("files"), &big, 0, false), 1.0), "capped at one");

    let mut lines = task(&["a"]);
    lines.est_lines = 100;
    assert!(close(score(&weights("lines"), &lines, 0, false), 0.25));
    lines.est_lines = 4000;
    assert!(close(score(&weights("lines"), &lines, 0, false), 1.0));

    assert!(close(score(&weights("importers"), &task(&["a"]), 10, false), 0.5));
    assert!(close(score(&weights("importers"), &task(&["a"]), 99, false), 1.0));

    let mut dep = task(&["a"]);
    assert!(close(score(&weights("new_dependency"), &dep, 0, false), 0.0));
    dep.new_dependencies = vec!["serde@1".into()];
    assert!(close(score(&weights("new_dependency"), &dep, 0, false), 1.0));

    assert!(close(score(&weights("prior_failure"), &task(&["a"]), 0, true), 1.0));
    assert!(close(score(&weights("prior_failure"), &task(&["a"]), 0, false), 0.0));
}

#[test]
fn risk_path_matches_the_patterns_for_files_and_folders() {
    let w = weights("risk_path");
    assert_eq!(score(&w, &task(&["src/auth/login.rs"]), 0, false), 1.0);
    assert_eq!(score(&w, &task(&["src/auth/"]), 0, false), 1.0, "a folder stands for its files");
    assert_eq!(score(&w, &task(&["db/migrations/0001.sql"]), 0, false), 1.0);
    assert_eq!(score(&w, &task(&["config/.env.local"]), 0, false), 1.0);
    assert_eq!(score(&w, &task(&["src/lib.rs", "docs/a.md"]), 0, false), 0.0);
}

#[test]
fn the_static_score_is_the_clamped_weighted_sum() {
    let defaults = Difficulty::default();
    let mut t = task(&["src/auth/a.rs", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
    t.est_lines = 400;
    t.new_dependencies = vec!["x@1".into()];
    let all = score(&defaults, &t, 20, true);
    assert!((all - 1.0).abs() < 1e-5, "{all}: the default weights add to one");
    let heavy = Difficulty { files: 1.0, lines: 1.0, ..Difficulty::default() };
    assert_eq!(score(&heavy, &t, 20, true), 1.0, "clamped");
    // one small file: 0.25 * 0.1 + 0.2 * 0.05
    let mut small = task(&["docs/a.md"]);
    small.est_lines = 20;
    assert!((score(&defaults, &small, 0, false) - 0.035).abs() < 1e-5);
}

fn scripted(answer: Decoded) -> Asker {
    Asker::scripted(Arc::new(move |use_, _, qs| {
        assert_eq!(use_, Use::Difficulty);
        qs.iter()
            .map(|_| Answer { probabilities: vec![0.9], decoded: answer, checkpoint: "fixture".into(), cached: false })
            .collect()
    }))
}

#[test]
fn judge_levels_are_normalised_and_unsure_is_none() {
    let t = task(&["a"]);
    for (level, want) in [(0, 0.0), (1, 0.25), (2, 0.5), (3, 0.75), (4, 1.0)] {
        assert_eq!(judge_difficulty(&scripted(Decoded::Score(level)), &t), Some(want));
    }
    assert_eq!(judge_difficulty(&scripted(Decoded::Unknown), &t), None);
    let off = scripted(Decoded::Score(4));
    off.set_mode(teff_gate::judge::JudgeMode::Off);
    assert_eq!(judge_difficulty(&off, &t), None, "no model tier");
    let static_score = score(&Difficulty::default(), &t, 0, false);
    assert_eq!(route(1.0, static_score, &routing()), Role::Worker);
}

fn soft(name: &str, task: Option<&str>, score: Option<f32>) -> CheckOutcome {
    CheckOutcome { name: name.into(), task: task.map(String::from), score, passed: score == Some(1.0), detail: String::new() }
}

#[test]
fn confidence_is_the_mean_of_the_tasks_own_soft_checks() {
    let result = GateResult {
        phase: Phase::Plan,
        verdict: GateVerdict::Yes,
        weight: 0.5,
        behaviour: Behaviour::Proceed,
        hard: vec![],
        soft: vec![
            soft("coverage", Some("T1"), Some(0.9)),
            soft("scope", Some("T1"), Some(0.7)),
            soft("coverage", Some("T2"), None),
            soft("past_failure", None, Some(0.0)),
        ],
        missing: vec![],
        conflicts: vec![],
        evidence_refs: vec![],
        notes: vec![],
    };
    assert!((confidence(&result, "T1") - 0.8).abs() < 1e-6, "not the plan weight");
    assert_eq!(confidence(&result, "T2"), 0.0, "an unsure answer counts nothing");
    assert_eq!(confidence(&result, "T3"), 1.0, "no soft checks, as the gate's own weight");
}

#[test]
fn tasks_are_validated_for_ids_titles_and_required_fields() {
    let good = json!([{"id":"T1","title":"a","steps":["s"],"write_set":["a"],"verification":["v"]}]);
    assert_eq!(Tasks.validate(&good), Ok(1));
    let parsed = parse_tasks(&good).unwrap();
    assert_eq!((parsed[0].est_lines, parsed[0].requirements.len()), (0, 0), "optional fields default");

    let cases = [
        (json!([]), "at least one"),
        (json!([{"id":"X1","title":"a","steps":[],"write_set":[],"verification":[]}]), "T1"),
        (json!([{"id":"T","title":"a","steps":[],"write_set":[],"verification":[]}]), "T1"),
        (json!([{"id":"T1","title":" ","steps":[],"write_set":[],"verification":[]}]), "title"),
        (json!([{"id":"T1","title":"a","steps":[],"write_set":[]}]), "verification"),
        (json!([
            {"id":"T1","title":"a","steps":[],"write_set":[],"verification":[]},
            {"id":"T1","title":"b","steps":[],"write_set":[],"verification":[]}
        ]), "twice"),
        (json!("T1"), "tasks"),
    ];
    for (value, needle) in cases {
        let err = Tasks.validate(&value).unwrap_err();
        assert!(err.contains(needle), "{value}: {err}");
    }
    let schema = Tasks.schema();
    assert_eq!(schema["type"], "array");
    assert_eq!(schema["items"]["properties"]["id"]["pattern"], "^T[0-9]+$");
    let required = schema["items"]["required"].as_array().unwrap();
    assert!(["id", "title", "steps", "write_set", "verification"].iter().all(|k| required.contains(&json!(k))));
}
