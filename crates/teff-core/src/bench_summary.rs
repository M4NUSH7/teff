//! Cost per solved task per arm: the median over the runs of the bench.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::bench_live::LiveRow;

/// One scored or unscored task run, as the summary reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub label: String,
    pub task: String,
    pub run: u32,
    pub scored: bool,
    pub solved: bool,
    pub cost_usd: f64,
    pub unpriced_calls: u64,
    pub turns: Option<u64>,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub seconds: f64,
}

impl From<&LiveRow> for Sample {
    fn from(row: &LiveRow) -> Self {
        Self {
            label: row.arm.name().to_string(),
            task: row.task.clone(),
            run: row.run,
            scored: row.outcome.is_scored(),
            solved: row.success,
            cost_usd: row.cost_usd,
            unpriced_calls: row.unpriced_calls,
            turns: Some(row.model_calls),
            input: row.input,
            output: row.output,
            cache_read: row.cache_read,
            cache_write: row.cache_write,
            seconds: row.seconds,
        }
    }
}

/// The figures of one arm, each the median over its runs.
#[derive(Clone, Debug, PartialEq)]
pub struct ArmSummary {
    pub label: String,
    pub runs: usize,
    pub quotable: bool,
    pub solved: Option<f64>,
    pub cost_per_solved: Option<f64>,
    pub turns_per_solved: Option<f64>,
    pub cached_share: Option<f64>,
    pub tokens: Option<f64>,
    pub seconds: Option<f64>,
    pub unpriced: bool,
}

/// The median of the values; `None` for no values.
pub fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() { return None; }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    Some(if sorted.len().is_multiple_of(2) {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    })
}

/// One summary per arm label, in the order labels first appear.
// [SOT:bench:summary] Median of the whole-task-set runs, per arm.
pub fn summarize(samples: &[Sample]) -> Vec<ArmSummary> {
    let mut labels: Vec<&str> = Vec::new();
    for sample in samples {
        if !labels.contains(&sample.label.as_str()) { labels.push(sample.label.as_str()); }
    }
    let mut summaries = Vec::with_capacity(labels.len());
    for label in labels {
        let mut runs: BTreeMap<u32, Vec<&Sample>> = BTreeMap::new();
        let mut unpriced = false;
        for sample in samples.iter().filter(|s| s.label == label) {
            let group = runs.entry(sample.run).or_default();
            if sample.scored {
                unpriced |= sample.unpriced_calls > 0;
                group.push(sample);
            }
        }
        let (mut solved, mut cost, mut turns, mut cached) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut tokens, mut seconds) = (Vec::new(), Vec::new());
        for group in runs.values() {
            if group.is_empty() { continue; }
            let wins = group.iter().filter(|s| s.solved).count() as f64;
            solved.push(wins);
            if wins > 0.0 {
                cost.push(group.iter().map(|s| s.cost_usd).sum::<f64>() / wins);
                if group.iter().all(|s| s.turns.is_some()) {
                    turns.push(group.iter().filter_map(|s| s.turns).sum::<u64>() as f64 / wins);
                }
            }
            let read: u64 = group.iter().map(|s| s.cache_read).sum();
            let divisor: u64 = group.iter().map(|s| s.input + s.cache_read + s.cache_write).sum();
            if divisor > 0 { cached.push(read as f64 / divisor as f64); }
            tokens.push(group.iter().map(|s| (s.input + s.output + s.cache_read + s.cache_write) as f64).sum::<f64>());
            seconds.push(group.iter().map(|s| s.seconds).sum::<f64>());
        }
        let count = solved.len();
        // A run with no scored sample is not counted, but its size of 0 still refuses the quote.
        let mut sizes = runs.values().map(Vec::len);
        let first = sizes.next();
        let same_size = sizes.all(|size| Some(size) == first);
        summaries.push(ArmSummary {
            label: label.to_string(),
            runs: count,
            quotable: count >= 3 && cost.len() >= 3 && same_size,
            solved: median(&solved),
            cost_per_solved: if unpriced { None } else { median(&cost) },
            turns_per_solved: median(&turns),
            cached_share: median(&cached),
            tokens: median(&tokens),
            seconds: median(&seconds),
            unpriced,
        });
    }
    summaries
}

fn number(value: Option<f64>, digits: usize) -> String {
    match value {
        Some(v) => format!("{:.digits$}", v),
        None => "n/a".into(),
    }
}

/// The Markdown block of the summary; empty for no samples.
pub fn render(samples: &[Sample]) -> String {
    let summaries = summarize(samples);
    if summaries.is_empty() { return String::new(); }
    let mut text = String::from("Cost per solved task (median of the runs)\n\nOne run of the whole task set gives its spend divided by the tasks it solved; each figure below is the median over the runs. Fewer than three runs is not quotable.\n\n");
    text.push_str("| Arm | Runs | Solved per run | Cost per solved USD | Turns per solved | Cached share | Tokens per run | Wall seconds per run | Quotable |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");
    for summary in &summaries {
        let cost = if summary.unpriced { "n/a (unpriced calls)".into() } else { number(summary.cost_per_solved, 6) };
        let cached = match summary.cached_share {
            Some(v) => format!("{:.1}%", v * 100.0),
            None => "n/a".into(),
        };
        let quotable = if summary.quotable { "yes".into() } else { format!("no ({} runs)", summary.runs) };
        let _ = writeln!(text, "| {} | {} | {} | {cost} | {} | {cached} | {} | {} | {quotable} |",
            summary.label, summary.runs, number(summary.solved, 1), number(summary.turns_per_solved, 1),
            number(summary.tokens, 0), number(summary.seconds, 1));
    }
    text
}
