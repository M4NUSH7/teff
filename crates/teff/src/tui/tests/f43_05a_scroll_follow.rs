//! Frozen tests of scrolling: the window follows the end, page keys move it, a pin survives a resize.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line as RLine;

use super::key;
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::{Block, Keyed};
use crate::tui::blocks::Store;
use crate::tui::scroll::ScrollState;

const W: u16 = 80;

fn line(text: &str) -> Line {
    Line::new(LineKind::Finding, vec![Span::plain(text)])
}

fn ctrl(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// A store of one block of `rows` short rows: no blank row stands between them.
fn store_of(rows: usize) -> Store {
    let mut store = Store::new();
    store.push(Block::Lines((0..rows).map(|i| line(&format!("row {i}"))).collect()));
    assert_eq!(store.count(W), rows, "one row per line is the setup of these tests");
    store
}

fn prose(words: usize) -> String {
    (0..words).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ")
}

fn press(scroll: &mut ScrollState, store: &mut Store, code: KeyCode, height: u16) -> Keyed {
    scroll.on_key(key(code), store, W, height)
}

#[test]
fn following_shows_the_last_rows() {
    let mut store = store_of(100);
    let scroll = ScrollState::default();
    assert_eq!(scroll.window(&mut store, W, 20), (80, true));
}

#[test]
fn page_up_moves_by_height_minus_one() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageUp, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (61, false));
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageUp, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (42, false));
}

#[test]
fn page_down_returns_and_follows() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    press(&mut scroll, &mut store, KeyCode::PageUp, 20);
    press(&mut scroll, &mut store, KeyCode::PageUp, 20);
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageDown, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (61, false));
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageDown, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (80, true));
}

#[test]
fn ctrl_home_and_end() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    assert_eq!(scroll.on_key(ctrl(KeyCode::Home), &mut store, W, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (0, false));
    assert_eq!(scroll.on_key(ctrl(KeyCode::End), &mut store, W, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (80, true));
}

#[test]
fn other_keys_pass() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    press(&mut scroll, &mut store, KeyCode::PageUp, 20);
    let before = scroll.clone();
    for code in [KeyCode::Char('a'), KeyCode::Up, KeyCode::Down, KeyCode::Enter, KeyCode::Home, KeyCode::End] {
        assert_eq!(press(&mut scroll, &mut store, code, 20), Keyed::Pass, "{code:?}");
    }
    assert_eq!(scroll, before, "a key that passes leaves the window where it was");
}

#[test]
fn pin_survives_a_resize() {
    let mut store = Store::new();
    for _ in 0..30 {
        store.push(Block::Lines(vec![line(&prose(40))]));
    }
    let scroll = ScrollState { top: Some((7, 0)) };
    let wide = scroll.window(&mut store, 120, 10);
    let narrow = scroll.window(&mut store, 60, 10);
    assert_eq!(wide, (store.row_of_block(120, 7), false));
    assert_eq!(narrow, (store.row_of_block(60, 7), false));
    assert_ne!(wide.0, narrow.0, "the two widths must differ for the check to mean anything");
    assert_eq!(scroll.top, Some((7, 0)), "reading the window does not move the pin");
}

#[test]
fn new_rows_do_not_move_a_pinned_window() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    press(&mut scroll, &mut store, KeyCode::PageUp, 20);
    press(&mut scroll, &mut store, KeyCode::PageUp, 20);
    let pinned = scroll.window(&mut store, W, 20);
    assert_eq!(pinned, (42, false));
    for i in 0..3 {
        store.push(Block::Lines(vec![line(&format!("late {i}"))]));
    }
    assert_eq!(scroll.window(&mut store, W, 20), pinned);
    // each late block stands under a blank row: 100 + 3 * 2 rows
    assert_eq!(ScrollState::default().window(&mut store, W, 20), (86, true), "a following window moves with the end");
}

#[test]
fn short_store_is_always_following() {
    let mut store = store_of(5);
    let mut scroll = ScrollState::default();
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageUp, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (0, true));
    assert_eq!(press(&mut scroll, &mut store, KeyCode::PageDown, 20), Keyed::Taken);
    assert_eq!(scroll.window(&mut store, W, 20), (0, true));
    assert_eq!(scroll.top, None);
}

#[test]
fn move_is_clamped_at_the_top() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    for _ in 0..10 {
        assert_eq!(press(&mut scroll, &mut store, KeyCode::PageUp, 20), Keyed::Taken);
    }
    assert_eq!(scroll.window(&mut store, W, 20), (0, false));
}

#[test]
fn visible_has_height_rows_or_fewer() {
    let mut store = store_of(100);
    let scroll = ScrollState::default();
    let rows = scroll.visible(&mut store, W, 20);
    assert_eq!(rows.len(), 20);
    assert_eq!(text(&rows[0]), "   row 80", "the text stands 3 columns in");
    assert_eq!(text(&rows[19]), "   row 99");
    let mut short = store_of(5);
    assert_eq!(scroll.visible(&mut short, W, 20).len(), 5);
}
