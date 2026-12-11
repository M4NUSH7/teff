//! Frozen tests of the sidebar: its mode by width and the rows of each section.

use std::time::Duration;

use ratatui::text::Line as RLine;
use teff_core::protocol::Event;
use unicode_width::UnicodeWidthStr;

use super::{app, usage};
use crate::transcript::Style;
use crate::tui::app::App;
use crate::tui::block::SidebarMode;
use crate::tui::palette;
use crate::tui::sidebar::{SIDEBAR_COLS, SidebarState, rows};

fn texts(rows: &[RLine<'static>]) -> Vec<String> {
    rows.iter().map(|r| r.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
}

fn trimmed(rows: &[RLine<'static>]) -> Vec<String> {
    texts(rows).iter().map(|t| t.trim().to_owned()).collect()
}

/// The sample app with a usage report: 62% cached, `$0.18`, context share `ctx`.
fn totals_app(ctx: f32) -> App {
    let mut app = app();
    app.on_event(&usage(38, 62, 0.18, ctx, "provider/model-x"));
    app
}

fn plan_event(steps: usize) -> Event {
    Event::Plan {
        tasks: steps as u32,
        understanding: "refresh tokens".into(),
        steps: (1..=steps).map(|i| format!("step number {i}")).collect(),
        revision: 0,
    }
}

fn diff_event(path: &str) -> Event {
    Event::Diff { path: path.into(), old: "a\n".into(), new: "b\n".into() }
}

fn side(app: &App, width: u16, height: u16) -> Vec<RLine<'static>> {
    rows(app, width, height, app.since)
}

#[test]
fn mode_follows_the_width() {
    let default = SidebarState::default();
    assert_eq!(default.mode(119), SidebarMode::Hidden);
    assert_eq!(default.mode(120), SidebarMode::Column);
    let open = SidebarState { pinned: Some(true) };
    assert_eq!(open.mode(80), SidebarMode::Overlay);
    assert_eq!(open.mode(120), SidebarMode::Column);
    let shut = SidebarState { pinned: Some(false) };
    assert_eq!(shut.mode(80), SidebarMode::Hidden);
    assert_eq!(shut.mode(200), SidebarMode::Hidden);
    assert_eq!(SIDEBAR_COLS, 32);
}

#[test]
fn toggle_flips_the_effective_mode() {
    let mut narrow = SidebarState::default();
    narrow.toggle(80);
    assert_eq!(narrow.mode(80), SidebarMode::Overlay);
    narrow.toggle(80);
    assert_eq!(narrow.mode(80), SidebarMode::Hidden);
    let mut wide = SidebarState::default();
    wide.toggle(120);
    assert_eq!(wide.mode(120), SidebarMode::Hidden);
}

#[test]
fn rows_are_exactly_height_and_fit() {
    let fresh = app();
    let mut full = totals_app(0.95);
    full.on_event(&plan_event(10));
    for i in 0..12 {
        full.on_event(&diff_event(&format!("{}/file{i}.rs", "d".repeat(50))));
    }
    let mut planned = totals_app(0.41);
    planned.on_event(&plan_event(3));
    let mut changed = totals_app(0.41);
    changed.on_event(&diff_event("src/a.rs"));
    for (name, app) in [("fresh", &fresh), ("full", &full), ("planned", &planned), ("changed", &changed)] {
        let out = side(app, 32, 30);
        assert_eq!(out.len(), 30, "{name}");
        for row in texts(&out) {
            assert!(UnicodeWidthStr::width(row.as_str()) <= 32, "{name}: {row:?}");
        }
    }
}

#[test]
fn meter_shows_ten_cells_and_the_percent() {
    let out = texts(&side(&totals_app(0.41), 32, 30));
    assert!(out.iter().any(|r| r.contains("[#####-----] 41%")), "{out:?}");
}

#[test]
fn meter_colour_bands() {
    for (ctx, band) in [(0.69, Style::Ok), (0.70, Style::Warn), (0.90, Style::Err)] {
        let out = side(&totals_app(ctx), 32, 30);
        let row = out
            .iter()
            .find(|r| r.spans.iter().any(|s| s.content.contains('#')))
            .unwrap_or_else(|| panic!("no meter row at {ctx}"));
        let span = row.spans.iter().find(|s| s.content.contains('#')).expect("the meter span");
        assert_eq!(span.style, palette::style(band), "context {ctx}");
    }
}

#[test]
fn cache_cost_and_time_lines() {
    let app = totals_app(0.41);
    let out = texts(&rows(&app, 32, 30, app.since + Duration::from_secs(724)));
    for want in ["62% cached", "$0.18", "12m 4s"] {
        assert!(out.iter().any(|r| r.contains(want)), "{want:?} in {out:?}");
    }
}

fn starts_with_ordinal(row: &str, n: usize) -> bool {
    row.starts_with(&format!("{n}. "))
}

#[test]
fn plan_section_lists_steps() {
    let mut three = app();
    three.on_event(&plan_event(3));
    let out = trimmed(&side(&three, 32, 40));
    for n in 1..=3 {
        assert!(out.iter().any(|r| starts_with_ordinal(r, n)), "step {n} in {out:?}");
    }
    assert!(out.iter().any(|r| r.contains("refresh tokens")), "the understanding comes first");

    let mut ten = app();
    ten.on_event(&plan_event(10));
    let out = trimmed(&side(&ten, 32, 40));
    for n in 1..=8 {
        assert!(out.iter().any(|r| starts_with_ordinal(r, n)), "step {n} in {out:?}");
    }
    for n in 9..=10 {
        assert!(!out.iter().any(|r| starts_with_ordinal(r, n)), "step {n} is cut: {out:?}");
    }
    assert!(out.iter().any(|r| r == "+2 more"), "{out:?}");
}

#[test]
fn files_section_is_newest_first_and_capped() {
    let mut app = app();
    for i in 1..=12 {
        app.on_event(&diff_event(&format!("src/f{i:02}.rs")));
    }
    let out = trimmed(&side(&app, 32, 40));
    let title = out.iter().position(|r| r == "files").unwrap_or_else(|| panic!("no files title in {out:?}"));
    let listed = &out[title + 1..title + 11];
    let newest: Vec<String> = (3..=12).rev().map(|i| format!("src/f{i:02}.rs")).collect();
    assert_eq!(listed, newest.as_slice());
    assert_eq!(out[title + 11], "+2 more");
}

#[test]
fn long_path_is_cut_from_the_left() {
    let path = format!("{}/handler.rs", "a".repeat(49));
    assert_eq!(path.chars().count(), 60);
    let mut app = app();
    app.on_event(&diff_event(&path));
    let out = texts(&side(&app, 32, 40));
    let row = out.iter().find(|r| r.contains("handler.rs")).unwrap_or_else(|| panic!("no path row in {out:?}"));
    assert!(row.trim_start().starts_with('\u{2026}'), "{row:?}");
    assert!(row.trim_end().ends_with("handler.rs"), "{row:?}");
    assert!(UnicodeWidthStr::width(row.as_str()) <= 32, "{row:?}");
}

#[test]
fn empty_sections_say_none() {
    let out = trimmed(&side(&app(), 32, 30));
    assert_eq!(out.iter().filter(|r| *r == "none").count(), 2, "{out:?}");
}
