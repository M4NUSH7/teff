//! The replay benchmark: the checked-in fixtures keep every string they expect (CI fails on a
//! lost one), and the harness itself reports a lost string.

use std::path::{Path, PathBuf};

use serde_json::json;
use teff_core::bench::{replay, report};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/replay")
}

#[test]
fn every_replay_fixture_keeps_its_expected_strings() {
    let rows = replay(&fixtures()).expect("replay");
    let lost: Vec<_> = rows
        .iter()
        .filter(|r| !r.lost.is_empty())
        .map(|r| (&r.name, &r.lost))
        .collect();
    assert!(lost.is_empty(), "strings lost by compression: {lost:?}");
}

#[test]
fn there_are_at_least_24_fixtures_across_the_three_kinds() {
    let rows = replay(&fixtures()).expect("replay");
    let of = |method: &str| rows.iter().filter(|r| r.method == method).count();
    assert!(rows.len() >= 24, "{} fixtures", rows.len());
    assert!(of("truncated") >= 10, "shell fixtures: {}", of("truncated"));
    assert!(of("outline") >= 7, "read fixtures: {}", of("outline"));
    assert!(of("collapsed") >= 7, "search fixtures: {}", of("collapsed"));
}

#[test]
fn the_fixtures_exercise_applied_and_unapplied_paths_and_really_save_bytes() {
    let rows = replay(&fixtures()).expect("replay");
    for method in ["truncated", "outline", "collapsed"] {
        let of = rows.iter().filter(|r| r.method == method);
        assert!(
            of.clone().any(|r| r.applied),
            "{method}: some fixture applies"
        );
        assert!(
            of.clone().any(|r| !r.applied),
            "{method}: some fixture is kept raw"
        );
        for r in of.filter(|r| r.applied) {
            assert!(
                r.bytes_after * 2 <= r.bytes_before,
                "{}: the half-size rule",
                r.name
            );
            assert!(
                r.tokens_after < r.tokens_before,
                "{}: tokens fall too",
                r.name
            );
        }
    }
}

#[test]
fn report_has_a_row_per_fixture_a_line_per_operation_and_a_total() {
    let rows = replay(&fixtures()).expect("replay");
    let text = report(&rows);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), rows.len() + 3 + 1);
    for method in ["collapsed", "outline", "truncated"] {
        assert!(
            lines.iter().any(|l| l.starts_with(&format!("{method}: "))),
            "{method}"
        );
    }
    let total = lines.last().unwrap();
    assert!(
        total.starts_with("bytes ") && total.ends_with("% saved, per operation)"),
        "{total}"
    );
}

fn write_fixture(dir: &Path, name: &str, value: serde_json::Value) {
    std::fs::write(dir.join(format!("{name}.json")), value.to_string()).unwrap();
}

/// A recorded shell output: error lines in the middle of a long log.
fn long_log() -> String {
    let mut lines: Vec<String> = (0..300)
        .map(|i| format!("INFO step {i} finished normally"))
        .collect();
    lines.insert(150, "ERROR step 150 failed: disk full".into());
    lines.insert(151, "a note about step 150 that matches nothing".into());
    lines.join("\n")
}

#[test]
fn a_string_the_compression_drops_is_reported_as_lost() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        "kept",
        json!({"name": "kept", "kind": "shell", "output": long_log(), "expect": ["ERROR step 150 failed: disk full"]}),
    );
    write_fixture(
        dir.path(),
        "dropped",
        json!({"name": "dropped", "kind": "shell", "output": long_log(),
               "expect": ["ERROR step 150 failed: disk full", "a note about step 150 that matches nothing"]}),
    );
    let rows = replay(dir.path()).unwrap();
    let by = |n: &str| rows.iter().find(|r| r.name == n).unwrap();
    assert!(by("kept").applied && by("kept").lost.is_empty());
    assert!(by("dropped").applied);
    assert_eq!(
        by("dropped").lost,
        ["a note about step 150 that matches nothing"]
    );
    assert!(report(&rows).contains("LOST [\"a note about step 150 that matches nothing\"]"));
}

#[test]
fn an_unapplied_rewrite_is_checked_against_the_original() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        "short",
        json!({"name": "short", "kind": "shell", "output": "one line\nerror: boom", "expect": ["error: boom", "never printed"]}),
    );
    let rows = replay(dir.path()).unwrap();
    assert!(!rows[0].applied);
    assert_eq!((rows[0].bytes_before, rows[0].bytes_after), (20, 20));
    assert_eq!(rows[0].lost, ["never printed"]);
}

#[test]
fn a_malformed_fixture_is_an_error_not_a_pass() {
    let dir = tempfile::tempdir().unwrap();
    write_fixture(
        dir.path(),
        "odd",
        json!({"name": "odd", "kind": "telepathy", "expect": []}),
    );
    assert!(
        replay(dir.path())
            .unwrap_err()
            .contains("unknown kind `telepathy`")
    );
    write_fixture(
        dir.path(),
        "odd",
        json!({"name": "odd", "kind": "read", "project": "nowhere", "path": "a.rs", "expect": []}),
    );
    assert!(
        replay(dir.path())
            .unwrap_err()
            .contains("no fixture project")
    );
    std::fs::write(dir.path().join("odd.json"), "{ not json").unwrap();
    assert!(replay(dir.path()).is_err());
}
