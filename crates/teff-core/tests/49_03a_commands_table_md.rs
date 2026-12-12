//! `commands::table_md::render`: the command table as Markdown, and `docs/commands.md` kept equal to it.

use std::path::Path;

use teff_core::commands::table_md::render;

const BEGIN: &str = "<!-- commands:begin -->";
const END: &str = "<!-- commands:end -->";

/// The primaries in table order, with the number of children each lists.
const PRIMARIES: [(&str, usize); 12] = [
    ("model", 7),
    ("settings", 6),
    ("session", 5),
    ("context", 3),
    ("agents", 6),
    ("workflow", 5),
    ("memory", 3),
    ("skills", 3),
    ("mcp", 3),
    ("providers", 5),
    ("permissions", 2),
    ("help", 2),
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
    let expected: Vec<String> = PRIMARIES.iter().map(|(name, _)| (*name).to_string()).collect();
    assert_eq!(headings, expected, "one `## /<name>` heading per primary, in table order");
}

#[test]
fn children_are_listed_with_summary() {
    let text = render();
    let samples = [
        ("model", "decision", "How decisions are judged: source, mode and consent"),
        ("session", "new", "Start a fresh session"),
        ("session", "quit", "End the session"),
        ("memory", "sot", "Edit the project's source-of-truth keywords"),
        ("mcp", "list", "List servers and toggle their tools"),
        ("help", "keys", "The keys and what they do"),
    ];
    for (primary, child, summary) in samples {
        let row = row_of(&text, primary, child);
        assert!(row.iter().any(|c| c == summary), "the row of `{primary} {child}` lacks its summary: {row:?}");
    }
    for (primary, children) in PRIMARIES {
        let lines = section_of(&text, primary);
        let rows = table_lines(&lines).len().saturating_sub(2);
        assert_eq!(rows, children, "/{primary} lists one row per child below a header and a separator row");
    }
    let session = section_of(&text, "session").join("\n");
    assert!(session.contains("Start, resume, compact or end a session"), "the summary of /session is missing");
}

#[test]
fn route_to_shows_the_target() {
    let text = render();
    let routed = [("agents", "stop", "orchestrator-kill"), ("memory", "compile", "compile-memory"), ("providers", "decisions", "providers-decisions")];
    for (primary, child, target) in routed {
        let row = row_of(&text, primary, child);
        let runs = row.last().unwrap();
        assert!(runs.contains(target), "the `Runs` cell of `{primary} {child}` is `{runs}`, not the target `{target}`");
    }
    for (primary, child) in [("context", "usage"), ("model", "main")] {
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
        let children = PRIMARIES.iter().find(|(n, _)| *n == name.as_str()).map_or(0, |(_, c)| *c);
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
