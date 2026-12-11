//! Tool schema size and first-turn payload of a live bench run.

use std::fmt::Write as _;

use crate::bench_live::{Arm, LiveRow};
use crate::protocol::{ContextCategory, ContextReport};

/// The median tool schema size, in tokens, above which an arm is marked over budget.
pub const TOOL_SCHEMA_BUDGET_TOKENS: u64 = 6_000;

/// The `Tools` row tokens and the prefix tokens of a context report.
pub fn from_report(report: &ContextReport) -> (u64, u64) {
    let tools = report.rows.iter().filter(|row| row.category == ContextCategory::Tools).map(|row| row.tokens).sum();
    (tools, report.prefix)
}

/// The billed input of the call with the smallest start time; 0 for no calls.
// [SOT:bench:payload] The first model request is the call with the smallest `at_ms`.
pub fn first_turn(calls: &[(i64, u64)]) -> u64 {
    calls.iter().min_by_key(|(at, _)| *at).map_or(0, |(_, tokens)| *tokens)
}

/// The payload tables of a run; empty when no scored row has a first-turn figure.
pub fn render(rows: &[LiveRow]) -> String {
    let scored: Vec<&LiveRow> = rows.iter().filter(|row| row.outcome.is_scored()).collect();
    if !scored.iter().any(|row| row.first_turn_tokens > 0) { return String::new(); }
    let mut text = String::from("Tool schema and first-turn payload\n\n| Task | Arm | Run | Tool schema tokens | Prefix tokens | First-turn tokens |\n|---|---|---:|---:|---:|---:|\n");
    for row in &scored {
        let _ = writeln!(text, "| {} | {} | {} | {} | {} | {} |", row.task.replace(['|', '\n', '\r'], " "),
            row.arm.name(), row.run, row.tool_schema_tokens, row.prefix_tokens, row.first_turn_tokens);
    }
    text.push_str("\n| Arm | Tool schema tokens (median) | Prefix tokens (median) | First-turn tokens (median) | Budget |\n|---|---:|---:|---:|---|\n");
    for arm in Arm::EVERY {
        let group: Vec<&LiveRow> = scored.iter().copied().filter(|row| row.arm == arm).collect();
        if group.is_empty() { continue; }
        // A 0 means the figure was never captured, so it takes no part in the median.
        let median = |figure: fn(&LiveRow) -> u64| crate::bench_summary::median(&group.iter().map(|row| figure(row)).filter(|&v| v > 0).map(|v| v as f64).collect::<Vec<_>>());
        let cell = |value: Option<f64>| value.map_or_else(|| "n/a".to_string(), |v| v.to_string());
        let (tools, prefix, first_turn) = (median(|row| row.tool_schema_tokens), median(|row| row.prefix_tokens), median(|row| row.first_turn_tokens));
        let budget = match tools {
            None => "n/a".to_string(),
            Some(tools) if tools <= TOOL_SCHEMA_BUDGET_TOKENS as f64 => "ok".to_string(),
            Some(_) => format!("over budget ({TOOL_SCHEMA_BUDGET_TOKENS})"),
        };
        let _ = writeln!(text, "| {} | {} | {} | {} | {budget} |", arm.name(), cell(tools), cell(prefix), cell(first_turn));
    }
    text
}
