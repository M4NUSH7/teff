//! Tests of the review fixes of the interface wave: failed tool rows, the trust question, fenced tables, replayed counts, the notice rows.

use std::path::Path;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Rect, Size};
use ratatui::text::Line as RLine;
use teff_core::protocol::{CallId, Event, OutputStyle, Role, ToolStatus};

use super::{app, finished, key, tool};
use crate::transcript::md_blocks::block_lines;
use crate::transcript::{Builder, LineKind};
use crate::tui::ShellInfo;
use crate::tui::block::Block;
use crate::tui::blocks;
use crate::tui::frame;
use crate::tui::full::{FullState, trust_app, trust_key};
use crate::tui::replay::counts_in;
use crate::tui::space;

fn row_text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn a_failed_tool_shows_its_first_output_row_under_its_head() {
    let width = 80;
    let mut builder = Builder::new(OutputStyle::Efficient);
    builder.set_width(width);
    builder.push(&tool("c1", Role::Orchestrator, None, "shell", "cargo test"));
    builder.push(&Event::ToolTail { call: CallId::from("c1"), text: "error: first row\nsecond row".to_owned() });
    let lines = builder.push(&finished("c1", ToolStatus::Failed, Some("exit 101")));
    let rows: Vec<String> = blocks::layout(&Block::Lines(lines), width).iter().map(row_text).collect();
    assert!(rows[0].contains("exit 101"), "the reason stays on the head: {rows:?}");
    assert!(!rows[0].contains("first row"), "the first output row is not joined to the head: {rows:?}");
    assert_eq!(rows[1].trim(), "error: first row", "it stands under the head: {rows:?}");
    assert_eq!(rows[1].find("error"), Some(usize::from(space::TEXT)), "at the text column: {rows:?}");
    assert_eq!(rows[2].trim(), "second row", "the later rows follow: {rows:?}");
}

#[test]
fn a_stray_enter_never_trusts_and_ctrl_d_is_not_now() {
    let info = ShellInfo { subagents_max: 0, style: OutputStyle::Efficient, initial_prompt: None, clear_on_start: false, resize_settle_ms: 0 };
    let summary = vec!["a hook".to_owned()];
    let mut app = trust_app(&info, &summary, Path::new("proj"));
    let mut state = FullState::new();
    let size = Size::new(80, 24);
    let now = Instant::now();
    assert!(app.ask_since.is_some(), "the question notes when it came up");
    assert!(!trust_key(&mut state, &mut app, key(KeyCode::Enter), size, now), "a stray Enter ends nothing");
    assert!(!trust_key(&mut state, &mut app, key(KeyCode::Char('y')), size, now), "and neither does a typed y");
    assert_eq!(app.trust_answer(), None, "nothing was trusted");
    assert!(app.asking.is_some(), "the question stays up");
    let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert!(trust_key(&mut state, &mut app, ctrl_d, size, now), "ctrl+d answers Not now");
    assert_eq!(app.trust_answer(), None, "and trusts nothing");
}

#[test]
fn a_table_inside_a_code_fence_stays_code() {
    let src = "Before.\n\n```md\n| a | b |\n|---|---|\n| 1 | 2 |\n```\n\nAfter.\n";
    let rows: Vec<String> = block_lines(src, LineKind::Finding, 80)
        .iter()
        .map(|l| l.spans.iter().map(|s| s.text.as_str()).collect::<String>())
        .collect();
    assert!(rows.iter().any(|r| r.contains("| a | b |")), "the table row is code as written: {rows:?}");
    assert!(rows.iter().any(|r| r.contains("|---|---|")), "so is its rule: {rows:?}");
}

#[test]
fn counts_come_only_from_the_stored_summary_form() {
    assert_eq!(counts_in("edited src/a.rs (+3 -1 lines)"), Some((3, 1)));
    assert_eq!(counts_in("edited src/a.rs (+3 \u{2212}1 lines)"), Some((3, 1)));
    assert_eq!(counts_in("diff: +12 -3 in the table"), None, "a diff of a shell output");
    assert_eq!(counts_in("range ^1.0 || >=+2 -4"), None, "a version range");
    assert_eq!(counts_in("(+12 -3)"), None, "a bracket without the word");
}

#[test]
fn a_wrapped_notice_is_counted_in_the_rows_the_plan_keeps() {
    let body = Rect::new(0, 0, 20, 30);
    let now = Instant::now();
    let idle = app();
    let mut armed = app();
    armed.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), now);
    assert!(armed.notice(now).is_some(), "the quit notice stands");
    let (calm, _) = frame::arrange(&idle, body, 3, false, now);
    let (plan, rows) = frame::arrange(&armed, body, 3, false, now);
    assert!(rows.foot.height >= 2, "the notice wraps over several rows: {}", rows.foot.height);
    assert_eq!(
        plan.chrome_height(),
        calm.chrome_height() + rows.foot.height - 1,
        "the plan keeps the extra rows of the notice"
    );
}
