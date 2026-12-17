//! `commands::table_md::render`: the command table as Markdown, and `docs/commands.md` kept equal to it.

use std::path::Path;

use teff_core::commands::table_md::render;

const BEGIN: &str = "<!-- commands:begin -->";
const END: &str = "<!-- commands:end -->";

/// The 17 listed commands in table order, with their summary and the number of listed children each shows.
const PRIMARIES: [(&str, &str, usize); 17] = [
    ("new", "Start a fresh session", 0),
    ("resume", "Open an earlier session", 0),
    ("rename", "Give this session a name", 0),
    ("model", "Choose the models", 0),
    ("settings", "Change how teff works", 0),
    ("compact", "Shrink the context now", 0),
    ("providers", "Connect model providers", 3),
    ("agents", "Running agents and replies", 3),
    ("context", "What fills the context, and the cost", 0),
    ("permissions", "What teff may do without asking", 0),
    ("memory", "What teff remembers here", 2),
    ("skills", "Show and hide skills", 0),
    ("mcp", "MCP servers and their tools", 1),
    ("workflow", "Waves, gate, git and branches", 4),
    ("handoff", "Write notes for the next session", 0),
    ("help", "Keys, commands and a health check", 3),
    ("quit", "End teff", 0),
];

/// One heading per primary, with the lines under it.
fn sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## /") {
            out.push((name.trim().to_string(), Vec::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push(line.to_string());
        }
    }
    out
}

fn section_of(text: &str, primary: &str) -> Vec<String> {
    sections(text)
        .into_iter()
        .find(|(name, _)| name == primary)
        .unwrap_or_else(|| panic!("no `## /{primary}` heading"))
        .1
}

fn table_lines(lines: &[String]) -> Vec<&String> {
    lines.iter().filter(|l| l.trim_start().starts_with('|')).collect()
}

fn cells(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|c| c.trim().trim_matches('`').to_string()).collect()
}

/// The table row of `child` under `primary`.
fn row_of(text: &str, primary: &str, child: &str) -> Vec<String> {
    let lines = section_of(text, primary);
    table_lines(&lines)
        .into_iter()
        .map(|l| cells(l.as_str()))
        .find(|c| c[0] == child || c[0].ends_with(&format!(" {child}")))
        .unwrap_or_else(|| panic!("no table row for `{primary} {child}`"))
}

#[test]
fn render_is_deterministic() {
    let first = render();
    assert!(!first.trim().is_empty(), "render() gave no text");
    assert_eq!(first, render());
}

#[test]
fn every_primary_has_a_heading() {
    let text = render();
    let headings: Vec<String> = text
        .lines()
        .filter_map(|l| l.strip_prefix("## /"))
        .map(|name| name.trim().to_string())
        .collect();
    let expected: Vec<String> = PRIMARIES.iter().map(|(name, _, _)| (*name).to_string()).collect();
    assert_eq!(headings, expected, "one `## /<name>` heading per listed command, in table order");
}

#[test]
fn children_are_listed_with_summary() {
    let text = render();
    let samples = [
        ("providers", "add", "Add a provider and its API key"),
        ("agents", "reply", "Answer an agent's open message"),
        ("memory", "compile", "Compile decisions and failed turns into memories"),
        ("mcp", "add", "Add an MCP server"),
        ("workflow", "branches", "List local branches with owner and neverprune"),
        ("help", "keys", "The keys and what they do"),
    ];
    for (primary, child, summary) in samples {
        let row = row_of(&text, primary, child);
        assert!(row.iter().any(|c| c == summary), "the row of `{primary} {child}` lacks its summary: {row:?}");
    }
    for (primary, _, children) in PRIMARIES {
        let lines = section_of(&text, primary);
        let rows = table_lines(&lines).len().saturating_sub(2);
        assert_eq!(rows, children, "/{primary} lists one row per listed child below a header and a separator row");
    }
    for (primary, summary, _) in PRIMARIES {
        let lines = section_of(&text, primary);
        let first = lines.iter().find(|l| !l.trim().is_empty()).map(|l| l.trim());
        assert_eq!(first, Some(summary), "the summary of /{primary} follows its heading");
    }
    for (primary, child) in [("memory", "keywords"), ("help", "commands"), ("help", "health")] {
        let row = row_of(&text, primary, child);
        assert!(row.len() >= 3 && !row[1].is_empty(), "the row of `{primary} {child}` has a summary: {row:?}");
    }
    assert!(!text.contains("## /session"), "/session stays runnable but is not listed");
}

#[test]
fn route_to_shows_the_target() {
    let text = render();
    let routed = [("agents", "batch", "batch"), ("memory", "compile", "compile-memory"), ("memory", "keywords", "sot"), ("help", "health", "doctor")];
    for (primary, child, target) in routed {
        let row = row_of(&text, primary, child);
        let runs = row.last().unwrap();
        assert!(runs.contains(target), "the `Runs` cell of `{primary} {child}` is `{runs}`, not the target `{target}`");
    }
    for (primary, child) in [("providers", "add"), ("mcp", "add")] {
        let runs = row_of(&text, primary, child).pop().unwrap();
        assert!(runs.contains("the primary"), "the `Runs` cell of `{primary} {child}` is `{runs}`");
    }
}

#[test]
fn no_children_prints_no_table() {
    let text = render();
    let before_first = text.split("## /").next().unwrap_or("");
    assert!(!before_first.contains('|'), "a table sits before the first heading");
    let all = sections(&text);
    assert_eq!(all.len(), PRIMARIES.len());
    for (name, lines) in &all {
        let bars = table_lines(lines).len();
        let children = PRIMARIES.iter().find(|(n, _, _)| *n == name.as_str()).map_or(0, |(_, _, c)| *c);
        if children == 0 {
            assert_eq!(bars, 0, "/{name} has no children and prints a table");
        } else {
            assert!(bars >= 3, "/{name} has children and no table with a header, a separator and rows");
        }
    }
}

#[test]
fn docs_commands_block_matches_render() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/commands.md");
    let doc = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(doc.matches(BEGIN).count(), 1, "docs/commands.md: expected one begin marker");
    assert_eq!(doc.matches(END).count(), 1, "docs/commands.md: expected one end marker");
    let block = doc.split_once(BEGIN).and_then(|(_, rest)| rest.split_once(END)).map(|(block, _)| block).expect("markers out of order");
    let rendered = render();
    let actual: Vec<&str> = block.trim_matches('\n').lines().collect();
    let expected: Vec<&str> = rendered.trim_matches('\n').lines().collect();
    assert!(expected.len() > 2, "render() gave no rows");
    for row in 0..actual.len().max(expected.len()) {
        assert_eq!(
            actual.get(row),
            expected.get(row),
            "docs/commands.md differs at row {}; regenerate with teff config commands --md",
            row + 1
        );
    }
}
