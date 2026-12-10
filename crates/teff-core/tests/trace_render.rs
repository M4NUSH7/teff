#[path = "fixtures/trace/support.rs"]
mod support;

use teff_core::trace::{collect::{Entry, EntryKind}, render};

#[test]
fn renderers_match_golden_bytes_and_repeat_exactly() {
    let (_tmp, db) = support::fixture();
    let t = support::trace(&db);
    for (render, golden) in [
        (render::markdown as fn(&_) -> String, include_str!("fixtures/trace/trace.md")),
        (render::json, include_str!("fixtures/trace/trace.json")),
        (render::text, include_str!("fixtures/trace/trace.txt")),
    ] {
        let output = render(&t);
        assert_eq!(output, golden.replace("\r\n", "\n"));
        assert_eq!(output, render(&t));
    }
}

#[test]
fn json_version_key_order_and_schema_are_pinned() {
    let (_tmp, db) = support::fixture();
    let output = render::json(&support::trace(&db));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["version"], 1);
    assert!(value["session"]["started_ms"].is_i64());
    assert!(value["timeline"][0]["at_ms"].is_i64());
    let positions: Vec<_> = ["version", "session", "summary", "timeline", "notes"].iter().map(|key| output.find(&format!("\"{key}\":")).unwrap()).collect();
    assert!(positions.windows(2).all(|p| p[0] < p[1]));
    let golden: serde_json::Value = serde_json::from_str(include_str!("fixtures/trace/trace.json")).unwrap();
    assert_eq!(value, golden);
    let mut missing_field = golden.clone();
    missing_field["summary"].as_object_mut().unwrap().remove("prefix_changes");
    assert_ne!(value, missing_field);
}

#[test]
fn text_keeps_the_newest_sixty_entries_and_markdown_keeps_every_entry() {
    let (_tmp, db) = support::fixture();
    let mut t = support::trace(&db);
    t.timeline = (0..65).map(|i| Entry { at_ms: i, turn: Some(1), session: "root-session".into(), kind: EntryKind::Prompt, agent: None, text: format!("event-{i:03}") }).collect();
    let text = render::text(&t);
    assert!(text.contains("... 5 earlier entries; use --md for all"));
    assert!(!text.contains("event-004")); assert!(text.contains("event-005") && text.contains("event-064"));
    assert_eq!(text.lines().filter(|l| l.contains("Prompt [")).count(), 60);
    let md = render::markdown(&t);
    assert!(md.contains("event-000") && md.contains("event-064"));
}
