use teff_core::bench_live::{Arm, LiveRow};
use teff_core::bench_record::{Outcome, Reason};
use teff_core::bench_summary::{Sample, median, render, summarize};

const HEADER: &str = "| Arm | Runs | Solved per run | Cost per solved USD | Turns per solved | Cached share | Tokens per run | Wall seconds per run | Quotable |";

fn sample(label: &str, run: u32, solved: bool, cost: f64) -> Sample {
    Sample {
        label: label.into(), task: "t".into(), run, scored: true, solved, cost_usd: cost, unpriced_calls: 0,
        turns: Some(1), input: 0, output: 0, cache_read: 0, cache_write: 0, seconds: 1.0,
    }
}

fn close(value: Option<f64>, want: f64) -> bool {
    value.is_some_and(|v| (v - want).abs() < 1e-9)
}

fn cells(out: &str, label: &str) -> Vec<String> {
    let prefix = format!("| {label} |");
    let line = out.lines().find(|l| l.starts_with(&prefix)).unwrap_or_else(|| panic!("no row for {label}\n{out}"));
    let parts: Vec<&str> = line.split('|').collect();
    parts[1..parts.len() - 1].iter().map(|c| c.trim().to_string()).collect()
}

fn three_runs(label: &str) -> Vec<Sample> {
    let mut samples = Vec::new();
    for run in 1..=3 {
        samples.push(sample(label, run, true, 0.30));
    }
    samples
}

#[test]
fn sample_from_a_live_row_maps_the_fields() {
    let mut row = LiveRow::empty("tiny", Arm::Baseline, 2, 4.5);
    row.outcome = Outcome::Passed;
    row.success = true;
    row.model_calls = 7;
    row.cost_usd = 0.25;
    row.input = 11;
    row.output = 12;
    row.cache_read = 13;
    row.cache_write = 14;
    row.unpriced_calls = 3;
    let sample = Sample::from(&row);
    assert_eq!(sample.label, "Baseline");
    assert_eq!(sample.task, "tiny");
    assert_eq!(sample.run, 2);
    assert_eq!(sample.turns, Some(7));
    assert!(sample.scored && sample.solved);
    assert_eq!((sample.input, sample.output, sample.cache_read, sample.cache_write), (11, 12, 13, 14));
    assert_eq!(sample.unpriced_calls, 3);
    assert!((sample.cost_usd - 0.25).abs() < 1e-12 && (sample.seconds - 4.5).abs() < 1e-12);
    let mut failed = LiveRow::empty("tiny", Arm::NoCompression, 1, 1.0);
    failed.outcome = Outcome::Failed;
    let failed = Sample::from(&failed);
    assert_eq!(failed.label, "NoCompression");
    assert!(failed.scored && !failed.solved);
    let mut unscored = LiveRow::empty("tiny", Arm::Baseline, 1, 1.0);
    unscored.outcome = Outcome::Unscored(Reason::TurnTimeout);
    assert!(!Sample::from(&unscored).scored);
}

#[test]
fn median_of_odd_even_and_empty() {
    assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), Some(2.5));
    assert_eq!(median(&[]), None);
    assert_eq!(median(&[5.0]), Some(5.0));
}

#[test]
fn three_runs_give_the_median_cost_per_solved() {
    let mut samples = Vec::new();
    for _ in 0..3 {
        samples.push(sample("Baseline", 1, true, 0.30));
        samples.push(sample("Baseline", 2, true, 0.40));
    }
    samples.push(sample("Baseline", 3, true, 0.20));
    samples.push(sample("Baseline", 3, true, 0.20));
    samples.push(sample("Baseline", 3, false, 0.20));
    let out = summarize(&samples);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].label, "Baseline");
    assert_eq!(out[0].runs, 3);
    assert!(close(out[0].cost_per_solved, 0.30), "{:?}", out[0].cost_per_solved);
    assert!(close(out[0].solved, 3.0), "{:?}", out[0].solved);
    assert!(!out[0].unpriced);
}

#[test]
fn a_run_with_no_solved_task_gives_no_figure() {
    let samples = [
        sample("Baseline", 1, true, 0.20),
        sample("Baseline", 2, true, 0.40),
        sample("Baseline", 3, false, 0.90),
    ];
    let out = summarize(&samples);
    assert_eq!(out[0].runs, 3);
    assert!(close(out[0].cost_per_solved, 0.30), "{:?}", out[0].cost_per_solved);
    assert!(close(out[0].turns_per_solved, 1.0), "{:?}", out[0].turns_per_solved);
}

#[test]
fn unscored_samples_are_ignored() {
    let mut samples = three_runs("Baseline");
    let mut stray = sample("Baseline", 1, true, 50.0);
    stray.scored = false;
    stray.unpriced_calls = 4;
    samples.push(stray);
    let mut lone = sample("Baseline", 9, true, 70.0);
    lone.scored = false;
    samples.push(lone);
    let out = summarize(&samples);
    assert_eq!(out[0].runs, 3);
    assert!(close(out[0].cost_per_solved, 0.30), "{:?}", out[0].cost_per_solved);
    assert!(close(out[0].solved, 1.0), "{:?}", out[0].solved);
    assert!(!out[0].unpriced);
}

#[test]
fn unpriced_calls_hide_the_cost() {
    let mut samples = three_runs("Baseline");
    samples[1].unpriced_calls = 1;
    let out = summarize(&samples);
    assert_eq!(out[0].cost_per_solved, None);
    assert!(out[0].unpriced);
    let text = render(&samples);
    let row = cells(&text, "Baseline");
    assert_eq!(row[3], "n/a (unpriced calls)", "{text}");
}

#[test]
fn fewer_than_three_runs_are_not_quotable() {
    let two = &three_runs("Baseline")[..2];
    let out = summarize(two);
    assert_eq!(out[0].runs, 2);
    assert!(!out[0].quotable);
    assert_eq!(cells(&render(two), "Baseline")[8], "no (2 runs)");
    let three = three_runs("Baseline");
    let out = summarize(&three);
    assert!(out[0].quotable);
    let text = render(&three);
    assert_eq!(cells(&text, "Baseline")[8], "yes", "{text}");
}

#[test]
fn cached_share_and_turns_follow_the_formulas() {
    let mut samples = vec![sample("Baseline", 1, true, 0.10), sample("Baseline", 1, true, 0.10), sample("Baseline", 1, true, 0.10)];
    for s in &mut samples {
        s.turns = Some(2);
    }
    samples[0].input = 100;
    samples[0].cache_read = 300;
    samples[0].cache_write = 100;
    samples[0].output = 50;
    let out = summarize(&samples);
    assert!(close(out[0].turns_per_solved, 2.0), "{:?}", out[0].turns_per_solved);
    assert!(close(out[0].tokens, 550.0), "{:?}", out[0].tokens);
    let text = render(&samples);
    let row = cells(&text, "Baseline");
    assert_eq!(row[4], "2.0", "{text}");
    assert_eq!(row[5], "60.0%", "{text}");
    assert_eq!(row[6], "550", "{text}");
    samples[1].turns = None;
    let out = summarize(&samples);
    assert_eq!(out[0].turns_per_solved, None);
    assert_eq!(cells(&render(&samples), "Baseline")[4], "n/a");
    let empty = [sample("Baseline", 1, true, 0.10)];
    assert_eq!(summarize(&empty)[0].cached_share, None);
    assert_eq!(cells(&render(&empty), "Baseline")[5], "n/a");
}

#[test]
fn render_lists_arms_in_first_seen_order_with_the_header() {
    let mut samples = three_runs("Zeta");
    samples.extend(three_runs("Alpha"));
    let out = summarize(&samples);
    let labels: Vec<&str> = out.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, ["Zeta", "Alpha"]);
    let text = render(&samples);
    assert!(text.contains("Cost per solved task (median of the runs)"), "{text}");
    assert!(text.lines().any(|l| l == HEADER), "{text}");
    let zeta = text.find("| Zeta |").expect("zeta row");
    let alpha = text.find("| Alpha |").expect("alpha row");
    assert!(zeta < alpha, "{text}");
    assert_eq!(cells(&text, "Zeta")[1], "3");
    assert_eq!(cells(&text, "Zeta")[3], "0.300000");
    assert!(render(&[]).is_empty());
    assert!(summarize(&[]).is_empty());
}
