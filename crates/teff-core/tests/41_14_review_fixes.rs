//! Review fixes: a harness line that never started, and payload medians over missing figures.

use std::fs;
use std::path::Path;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::bench_extern::{HarnessSpec, RunOutput, Runner, UsageMode, run_harness};
use teff_core::bench_live::{Arm, LiveRow, LiveTask};
use teff_core::bench_payload::render;
use teff_core::bench_record::Outcome;
use teff_core::bench_resume::RowRecord;
use teff_core::bench_summary::Sample;

/// Answers every run with one exit code and no timeout.
struct Scripted(Option<i32>);

impl Runner for Scripted {
    fn run<'a>(&'a self, _line: &'a str, _dir: &'a Path, _timeout: Duration) -> BoxFuture<'a, RunOutput> {
        Box::pin(async move { RunOutput { code: self.0, stdout: "PASS".into(), seconds: 2.5, timed_out: false } })
    }
}

/// One run whose passing check leaves a marker file; returns the sample and whether the check ran.
async fn one_run(code: Option<i32>) -> (Sample, bool) {
    let temp = tempfile::tempdir().unwrap();
    let projects = temp.path().join("projects");
    fs::create_dir_all(projects.join("tiny")).unwrap();
    fs::write(projects.join("tiny/value.txt"), "fixture").unwrap();
    let marker = temp.path().join("checked.txt");
    let check = format!("echo ran > \"{}\"", marker.to_string_lossy().replace('\\', "/"));
    let task = LiveTask { name: "tiny".into(), project: "tiny".into(), prompt: "Answer PASS.".into(), check };
    let spec = HarnessSpec { name: "other".into(), command: "tool {prompt_file}".into(), model: "m1".into(), timeout_s: 600, usage: UsageMode::None };
    let mut samples = run_harness(&spec, &[task], &projects, 1, &Scripted(code)).await;
    assert_eq!(samples.len(), 1);
    (samples.remove(0), marker.exists())
}

#[tokio::test]
async fn a_run_that_never_started_is_unscored() {
    let (sample, checked) = one_run(None).await;
    assert!(!sample.scored && !sample.solved, "{sample:?}");
    assert!(!checked, "the check ran");
}

#[tokio::test]
async fn a_nonzero_exit_is_still_scored() {
    let (sample, checked) = one_run(Some(1)).await;
    assert!(sample.scored && sample.solved, "{sample:?}");
    assert!(checked, "the check did not run");
}

/// A scored passing row with the payload figures, built through a stored record.
fn row(run: u32, figures: [u64; 3]) -> LiveRow {
    let mut value = serde_json::to_value(RowRecord::from(&LiveRow::empty("tiny", Arm::Baseline, run, 1.0))).unwrap();
    value["success"] = json!(true);
    value["outcome"] = serde_json::to_value(Outcome::Passed).unwrap();
    for (name, figure) in ["tool_schema_tokens", "prefix_tokens", "first_turn_tokens"].into_iter().zip(figures) {
        value[name] = json!(figure);
    }
    LiveRow::from(serde_json::from_value::<RowRecord>(value).unwrap())
}

/// The cells of the Baseline row of the median table.
fn arm_cells(rows: &[LiveRow]) -> Vec<String> {
    let text = render(rows);
    let line = text.lines().find(|l| l.starts_with("| Baseline |")).unwrap_or_else(|| panic!("no arm row in:\n{text}"));
    line.split('|').map(|cell| cell.trim().to_string()).collect()
}

#[test]
fn medians_skip_rows_without_the_figure() {
    let cells = arm_cells(&[row(1, [0, 0, 0]), row(2, [0, 0, 9000]), row(3, [7000, 8000, 0])]);
    assert_eq!(cells[2..6], ["7000", "8000", "9000", "over budget (6000)"], "{cells:?}");
}

#[test]
fn a_median_with_no_figure_is_na() {
    let cells = arm_cells(&[row(1, [0, 0, 500])]);
    assert_eq!(cells[2..6], ["n/a", "n/a", "500", "n/a"], "{cells:?}");
}
