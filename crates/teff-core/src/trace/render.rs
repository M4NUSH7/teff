use std::fmt::Write;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::collect::{Entry, SessionHead, Summary, Trace};

fn date(ms: i64, format: &str) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|t| t.format(format).to_string()).unwrap_or_else(|| ms.to_string())
}

fn short(id: &str) -> String { crate::hexid::short(id).to_string() }

/// `root-ses`, then the agent's label and display id when the session is an agent's.
fn who(e: &Entry) -> String {
    match &e.agent { Some(agent) => format!("{} {agent}", short(&e.session)), None => short(&e.session) }
}

fn plain(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn escaped(s: &str) -> String {
    plain(s).replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('\\', "\\\\").replace('|', "\\|").replace('`', "\\`").replace('*', "\\*").replace('_', "\\_")
}

struct Section {
    name: &'static str,
    columns: Vec<&'static str>,
    rows: Vec<Vec<String>>,
}

fn sections(s: &Summary) -> Vec<Section> {
    vec![
        Section { name: "Tokens by phase", columns: vec!["phase", "calls", "input", "output", "cache_read", "cache_write", "reasoning", "cost_usd"], rows: s.tokens.iter().map(|p| vec![p.phase.clone(), p.calls.to_string(), p.input.to_string(), p.output.to_string(), p.cache_read.to_string(), p.cache_write.to_string(), p.reasoning.to_string(), format!("{:.6}", p.cost_usd)]).collect() },
        Section { name: "Tools by outcome", columns: vec!["tool", "ok", "failed", "denied", "cancelled"], rows: s.tools.iter().map(|p| vec![p.tool.clone(), p.ok.to_string(), p.failed.to_string(), p.denied.to_string(), p.cancelled.to_string()]).collect() },
        Section { name: "Permissions", columns: vec!["asked", "allowed_once", "allowed_always", "denied", "by_rule", "by_mode"], rows: vec![vec![s.permissions.asked.to_string(), s.permissions.allowed_once.to_string(), s.permissions.allowed_always.to_string(), s.permissions.denied.to_string(), s.permissions.by_rule.to_string(), s.permissions.by_mode.to_string()]] },
        Section { name: "Gate decisions", columns: vec!["phase", "behaviour", "count"], rows: s.gate.iter().map(|p| vec![p.phase.clone(), p.behaviour.clone(), p.count.to_string()]).collect() },
        Section { name: "Judge", columns: vec!["total", "unknown"], rows: vec![vec![s.judge.total.to_string(), s.judge.unknown.to_string()]] },
        Section { name: "Judge by use", columns: vec!["name", "total", "unknown"], rows: s.judge.by_use.iter().map(|p| vec![p.name.clone(), p.total.to_string(), p.unknown.to_string()]).collect() },
        Section { name: "Judge by tier", columns: vec!["tier", "total", "unknown"], rows: s.judge.by_tier.iter().map(|p| vec![p.tier.clone(), p.total.to_string(), p.unknown.to_string()]).collect() },
        Section { name: "Loops", columns: vec!["kind", "tool", "count", "first_turn"], rows: s.loops.iter().map(|p| vec![p.kind.clone(), p.tool.clone(), p.count.to_string(), p.first_turn.to_string()]).collect() },
        Section { name: "Deviations", columns: vec!["total", "allowed", "denied", "escalated", "defaulted"], rows: vec![vec![s.deviations.total.to_string(), s.deviations.allowed.to_string(), s.deviations.denied.to_string(), s.deviations.escalated.to_string(), s.deviations.defaulted.to_string()]] },
        Section { name: "Overrides", columns: vec!["outcome", "count"], rows: s.overrides.iter().map(|p| vec![p.outcome.clone(), p.count.to_string()]).collect() },
        Section { name: "Efficiency", columns: vec!["prefix_changes", "cost_usd"], rows: vec![vec![s.prefix_changes.to_string(), format!("{:.6}", s.cost_usd)]] },
    ]
}

pub fn text(t: &Trace) -> String {
    let mut out = format!("session {} {} {} {} turns\nUTC offset +00:00\n", short(&t.session.id), plain(&t.session.project), date(t.session.started_ms, "%Y-%m-%d"), t.session.turns);
    for section in sections(&t.summary) {
        let _ = writeln!(out, "\n{}", section.name);
        if section.rows.is_empty() { out.push_str("none\n"); continue; }
        let mut rows = vec![section.columns.iter().map(|s| s.to_string()).collect::<Vec<_>>()];
        rows.extend(section.rows.into_iter().map(|r| r.into_iter().map(|s| plain(&s)).collect()));
        let widths: Vec<_> = (0..section.columns.len()).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
        for row in rows {
            let line = row.iter().enumerate().map(|(i, cell)| if i + 1 == row.len() { cell.clone() } else { format!("{}{}", cell, " ".repeat(widths[i] - cell.chars().count() + 2)) }).collect::<String>();
            let _ = writeln!(out, "{line}");
        }
    }
    out.push_str("\nTimeline\n");
    let earlier = t.timeline.len().saturating_sub(60);
    if earlier > 0 { let _ = writeln!(out, "... {earlier} earlier entries; use --md for all"); }
    for e in t.timeline.iter().skip(earlier) {
        let turn = e.turn.map_or_else(|| "-".into(), |n| n.to_string());
        let _ = writeln!(out, "{} t{} {:?} [{}] {}", date(e.at_ms, "%H:%M:%S%.3f"), turn, e.kind, who(e), plain(&e.text));
    }
    if !t.notes.is_empty() {
        out.push_str("\nNotes\n");
        for note in &t.notes { let _ = writeln!(out, "{}", plain(note)); }
    }
    out
}

fn table(out: &mut String, columns: &[&str], rows: &[Vec<String>]) {
    let _ = writeln!(out, "| {} |", columns.join(" | "));
    let _ = writeln!(out, "| {} |", vec!["---"; columns.len()].join(" | "));
    for row in rows { let _ = writeln!(out, "| {} |", row.iter().map(|s| escaped(s)).collect::<Vec<_>>().join(" | ")); }
}

// [SOT:trace:render] Render the full timeline and all summary parts in deterministic UTC markdown.
pub fn markdown(t: &Trace) -> String {
    let s = &t.session;
    let mut out = format!("# Trace {}\n\n", escaped(&short(&s.id)));
    table(&mut out, &["Field", "Value"], &[
        vec!["Session".into(), s.id.clone()], vec!["Project".into(), s.project.clone()],
        vec!["Role".into(), s.role.clone()], vec!["Model".into(), s.model.clone().unwrap_or_else(|| "none".into())],
        vec!["Started".into(), date(s.started_ms, "%Y-%m-%d %H:%M:%S%.3f")],
        vec!["Ended".into(), s.ended_ms.map_or_else(|| "none".into(), |ms| date(ms, "%Y-%m-%d %H:%M:%S%.3f"))],
        vec!["UTC offset".into(), "+00:00".into()], vec!["Turns".into(), s.turns.to_string()], vec!["Children".into(), s.children.to_string()],
    ]);
    out.push_str("\n## Summary\n");
    for section in sections(&t.summary) {
        let _ = writeln!(out, "\n### {}\n", section.name);
        if section.rows.is_empty() { out.push_str("none\n"); }
        else { table(&mut out, &section.columns, &section.rows); }
    }
    out.push_str("\n## Timeline\n\n");
    if t.timeline.is_empty() { out.push_str("none\n"); }
    for e in &t.timeline {
        let turn = e.turn.map_or_else(|| "-".into(), |n| n.to_string());
        let _ = writeln!(out, "- `{}` t{} **{:?}** [{}] {}", date(e.at_ms, "%H:%M:%S%.3f"), turn, e.kind, escaped(&e.agent.as_ref().map_or_else(|| e.session.clone(), |a| format!("{} {a}", e.session))), escaped(&e.text));
    }
    out.push_str("\n## Notes\n\n");
    if t.notes.is_empty() { out.push_str("none\n"); }
    for note in &t.notes { let _ = writeln!(out, "- {}", escaped(note)); }
    out
}

pub fn json(t: &Trace) -> String {
    #[derive(Serialize)]
    struct Document<'a> {
        version: u32,
        session: &'a SessionHead,
        summary: &'a Summary,
        timeline: &'a [Entry],
        notes: &'a [String],
    }
    let document = Document { version: 1, session: &t.session, summary: &t.summary, timeline: &t.timeline, notes: &t.notes };
    format!("{}\n", serde_json::to_string_pretty(&document).expect("trace contains serializable values"))
}
