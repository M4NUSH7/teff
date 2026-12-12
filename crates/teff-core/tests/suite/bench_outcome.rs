use std::fs;
use std::path::{Path, PathBuf};

use teff_core::bench_live::{Arm, BenchError, LiveRow, write_results};
use teff_core::bench_record::{CheckResult, Outcome, Reason, RunFacts, classify, task_set_revision};
use teff_gate::ask::{ScriptedUseCount, Use};

fn completed() -> RunFacts {
    RunFacts { session_started: true, turn_ended: true, check: Some(CheckResult::Passed), ..Default::default() }
}

#[test]
fn classification_reasons_and_precedence() {
    let cases = [
        (RunFacts { setup_failed: true, ..completed() }, Outcome::Unscored(Reason::SetupFailed)),
        (RunFacts { session_started: false, ..completed() }, Outcome::Unscored(Reason::SessionNotStarted)),
        (RunFacts { timed_out: true, ..completed() }, Outcome::Unscored(Reason::TurnTimeout)),
        (RunFacts { turn_error: true, ..completed() }, Outcome::Unscored(Reason::TurnError)),
        (RunFacts { shutdown_timed_out: true, ..completed() }, Outcome::Unscored(Reason::ShutdownTimeout)),
        (RunFacts { turn_ended: false, ..completed() }, Outcome::Unscored(Reason::SessionEnded)),
        (RunFacts { check: None, ..completed() }, Outcome::Unscored(Reason::CheckNotRun)),
        (RunFacts { check: Some(CheckResult::NotRun), ..completed() }, Outcome::Unscored(Reason::CheckNotRun)),
        (completed(), Outcome::Passed),
        (RunFacts { check: Some(CheckResult::Failed), ..completed() }, Outcome::Failed),
        (RunFacts { setup_failed: true, session_started: false, timed_out: true, turn_error: true,
            shutdown_timed_out: true, turn_ended: false, check: None }, Outcome::Unscored(Reason::SetupFailed)),
        (RunFacts { session_started: false, timed_out: true, turn_error: true, ..completed() }, Outcome::Unscored(Reason::SessionNotStarted)),
        (RunFacts { timed_out: true, turn_error: true, shutdown_timed_out: true, ..completed() }, Outcome::Unscored(Reason::TurnTimeout)),
        (RunFacts { turn_error: true, shutdown_timed_out: true, ..completed() }, Outcome::Unscored(Reason::TurnError)),
        (RunFacts { shutdown_timed_out: true, turn_ended: false, ..completed() }, Outcome::Unscored(Reason::ShutdownTimeout)),
        (RunFacts { turn_ended: false, check: Some(CheckResult::Failed), ..completed() }, Outcome::Unscored(Reason::SessionEnded)),
        (RunFacts { turn_ended: false, check: None, ..completed() }, Outcome::Unscored(Reason::SessionEnded)),
    ];
    for (facts, expected) in cases {
        assert_eq!(classify(&facts), expected, "{facts:?}");
    }
}

#[test]
fn labels_and_scoring_cover_every_outcome() {
    assert_eq!(Outcome::Passed.label(), "passed");
    assert_eq!(Outcome::Failed.label(), "failed");
    assert!(Outcome::Passed.is_scored());
    assert!(Outcome::Failed.is_scored());
    for (reason, label) in [
        (Reason::SetupFailed, "setup failed"),
        (Reason::SessionNotStarted, "session not started"),
        (Reason::TurnTimeout, "turn timeout"),
        (Reason::TurnError, "turn error"),
        (Reason::SessionEnded, "session ended early"),
        (Reason::ShutdownTimeout, "shutdown timeout"),
        (Reason::CheckNotRun, "check not run"),
    ] {
        let outcome = Outcome::Unscored(reason);
        assert_eq!(reason.as_str(), label);
        assert_eq!(outcome.label(), format!("unscored: {label}"));
        assert!(!outcome.is_scored());
        let encoded = serde_json::to_string(&outcome).unwrap();
        assert_eq!(serde_json::from_str::<Outcome>(&encoded).unwrap(), outcome);
    }
    let empty = LiveRow::empty("task", Arm::Baseline, 1, 0.0);
    assert_eq!(empty.outcome, Outcome::Unscored(Reason::SessionNotStarted));
    assert!(!empty.success);
}

fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let tasks = root.join("tasks");
    let project = root.join("projects/tiny");
    fs::create_dir_all(&tasks).unwrap();
    fs::create_dir_all(project.join("nested")).unwrap();
    fs::write(tasks.join("tiny.toml"), "name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value'\ncheck = 'echo checked'\n").unwrap();
    fs::write(project.join("nested/value.txt"), "a").unwrap();
    (tasks, project)
}

#[test]
fn revision_tracks_only_task_declarations_and_referenced_files() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, project) = fixture(temp.path());
    let original = task_set_revision(&tasks).unwrap();
    assert_eq!(original.len(), 16);
    assert!(original.starts_with("ts1-"));
    assert!(original[4..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(task_set_revision(&tasks).unwrap(), original);

    let declaration = fs::read_to_string(tasks.join("tiny.toml")).unwrap();
    fs::write(tasks.join("tiny.toml"), declaration.replace("Read value", "Read other")).unwrap();
    assert_ne!(task_set_revision(&tasks).unwrap(), original);
    fs::write(tasks.join("tiny.toml"), &declaration).unwrap();
    fs::write(project.join("nested/value.txt"), "b").unwrap();
    assert_ne!(task_set_revision(&tasks).unwrap(), original);
    fs::write(project.join("nested/value.txt"), "a").unwrap();
    fs::write(project.join("added.txt"), "new").unwrap();
    assert_ne!(task_set_revision(&tasks).unwrap(), original);
    fs::rename(project.join("added.txt"), project.join("renamed.txt")).unwrap();
    let renamed = task_set_revision(&tasks).unwrap();
    fs::rename(project.join("renamed.txt"), project.join("added.txt")).unwrap();
    assert_ne!(task_set_revision(&tasks).unwrap(), renamed);
    fs::remove_file(project.join("added.txt")).unwrap();

    let other = temp.path().join("projects/unused");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("value.txt"), "ignored").unwrap();
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::write(project.join(".git/config"), "ignored").unwrap();
    fs::write(project.join(".env"), "fixture only").unwrap();
    fs::write(project.join("nested/.env.local"), "fixture only").unwrap();
    fs::create_dir_all(project.join(".env.test")).unwrap();
    fs::write(project.join(".env.test/value.txt"), "ignored").unwrap();
    fs::write(tasks.join("ignored.txt"), "ignored").unwrap();
    assert_eq!(task_set_revision(&tasks).unwrap(), original);
    fs::write(other.join("value.txt"), "also ignored").unwrap();
    assert_eq!(task_set_revision(&tasks).unwrap(), original);
    assert!(!project.join(".git/teff-bench-answer.txt").exists());
}

#[test]
fn revision_requires_the_referenced_project() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, project) = fixture(temp.path());
    fs::rename(&project, project.with_file_name("missing")).unwrap();
    assert!(matches!(task_set_revision(&tasks), Err(BenchError::Invalid(_))));
}

#[test]
fn revision_refuses_symbolic_links_when_supported() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, project) = fixture(temp.path());
    let target = project.join("nested/value.txt");
    let link = project.join("link.txt");
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_file(&target, &link);
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(&target, &link);
    #[cfg(not(any(windows, unix)))]
    let result: std::io::Result<()> = Err(std::io::Error::other("symbolic links unavailable"));
    if result.is_err() { return; }
    assert!(matches!(task_set_revision(&tasks), Err(BenchError::Invalid(message)) if message.contains("symbolic link")));
}

fn row(arm: Arm, run: u32, outcome: Outcome, amount: u64) -> LiveRow {
    let mut row = LiveRow::empty("tiny", arm, run, amount as f64);
    row.outcome = outcome;
    row.success = outcome == Outcome::Passed;
    row.input = 10 * amount;
    row.output = 20 * amount;
    row.cache_read = 30 * amount;
    row.cache_write = 40 * amount;
    row.cost_usd = amount as f64;
    row.tool_bytes = 40 * amount;
    row.scripted_questions = 2 * amount;
    row.scripted_unknown = amount;
    row.scripted_use_counts = vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2 * amount, unknown: amount, skipped: 0 })];
    row
}

#[test]
fn report_splits_scored_totals_spend_and_matched_pairs() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("report.md");
    let mut unscored = row(Arm::Baseline, 2, Outcome::Unscored(Reason::TurnTimeout), 9);
    unscored.failure = Some("turn exceeded 600 seconds".into());
    unscored.unpriced_calls = 7;
    let rows = [
        row(Arm::Baseline, 1, Outcome::Passed, 1), unscored,
        row(Arm::NoCompression, 1, Outcome::Failed, 2),
        row(Arm::NoCompression, 2, Outcome::Passed, 3),
    ];
    write_results(&out, "fixture", &rows).unwrap();
    let report = fs::read_to_string(out).unwrap();
    for expected in [
        "| Task | Arm | Run | Outcome |", "| tiny | Baseline | 1 | passed |",
        "| tiny | NoCompression | 1 | failed |", "| tiny | Baseline | 2 | unscored: turn timeout |",
        "turn exceeded 600 seconds", "| Arm | Runs | Scored | Unscored | Successes | Success rate | Tokens | Spend USD | Cost USD |",
        "| Baseline | 2 | 1 | 1 | 1 | 100.0% | 100 | 10.000000 | 1.000000 | 40 | 1.000 | 2 | 1 | 0 |",
        "| NoCompression | 2 | 2 | 0 | 1 | 50.0% | 500 | 5.000000 | 5.000000 | 200 | 5.000 | 10 | 5 | 0 |",
        "| Arm | Pairs | Excluded pairs | Token delta | Output token delta |", "| NoCompression | 1 | 1 | +100 | +20 | +100.00 | +1.000000 | -100.00 |",
        "| Baseline | NeedsPlan | 2 | 1 | 0 |", "| NoCompression | NeedsPlan | 10 | 5 | 0 |",
    ] {
        assert!(report.contains(expected), "missing {expected}\n{report}");
    }
    assert!(report.contains("| 9.000000 | 360 | 9.000 | 18 | 9 | 7 | turn exceeded 600 seconds |"));
}

#[test]
fn report_with_only_unscored_runs_has_no_rate_or_delta() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("report.md");
    let rows = [
        row(Arm::Baseline, 1, Outcome::Unscored(Reason::TurnTimeout), 2),
        row(Arm::NoCompression, 1, Outcome::Failed, 3),
        row(Arm::Baseline, 2, Outcome::Passed, 1),
        row(Arm::KeepNarration, 2, Outcome::Unscored(Reason::CheckNotRun), 4),
    ];
    write_results(&out, "fixture", &rows).unwrap();
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("| KeepNarration | 1 | 0 | 1 | 0 | n/a | 0 | 4.000000 | 0.000000 | 0 | 0.000 | 0 | 0 | 0 |"));
    for arm in ["NoCompression", "KeepNarration"] {
        assert!(report.contains(&format!("| {arm} | 0 | 1 | n/a | n/a | n/a | n/a | n/a |")));
    }
    assert!(!report.contains("NaN"));
    assert!(!report.contains("inf"));
    write_results(&out, "fixture", &rows[..1]).unwrap();
    let report = fs::read_to_string(out).unwrap();
    assert!(report.contains("| Baseline | 1 | 0 | 1 | 0 | n/a | 0 | 2.000000 | 0.000000 |"));
    assert!(report.contains("Scripted per use: none counted."));
    assert!(!report.contains("| NoCompression |"));
}
