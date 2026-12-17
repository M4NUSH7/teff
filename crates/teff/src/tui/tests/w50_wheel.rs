//! Tests of the wheel: the report switches on the alternate screen and the three-row notch of the scroll window.

use std::sync::MutexGuard;

use crate::transcript::{Line, LineKind, Span};
use crate::tui::alt;
use crate::tui::block::Block;
use crate::tui::blocks::Store;
use crate::tui::scroll::{ScrollState, WHEEL_ROWS};

/// Takes the lock and clears the flag.
fn exclusive() -> MutexGuard<'static, ()> {
    let guard = super::ALT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    alt::mouse_off_to(&mut Vec::new()).unwrap();
    guard
}

/// A store of one block of `rows` short rows: no blank row stands between them.
fn store_of(rows: usize) -> Store {
    let mut store = Store::new();
    store.push(Block::Lines((0..rows).map(|i| Line::new(LineKind::Finding, vec![Span::plain(format!("row {i}"))])).collect()));
    store
}

#[test]
fn the_wheel_reports_are_the_button_and_sgr_modes_only() {
    assert_eq!(alt::MOUSE_ON, b"\x1b[?1000h\x1b[?1006h");
    assert_eq!(alt::MOUSE_OFF, b"\x1b[?1006l\x1b[?1000l");
    assert!(!String::from_utf8_lossy(alt::MOUSE_ON).contains("1002") && !String::from_utf8_lossy(alt::MOUSE_ON).contains("1003"), "no motion reports");
}

#[test]
fn mouse_on_writes_once_and_mouse_off_undoes_it() {
    let _lock = exclusive();
    const { assert!(alt::WHEEL, "the wheel is on by default") };
    let mut out = Vec::new();
    alt::mouse_on(&mut out).unwrap();
    alt::mouse_on(&mut out).unwrap();
    assert_eq!(out, alt::MOUSE_ON, "the second call writes nothing");
    let mut off = Vec::new();
    alt::mouse_off_to(&mut off).unwrap();
    assert_eq!(off, alt::MOUSE_OFF);
    let mut again = Vec::new();
    alt::mouse_off_to(&mut again).unwrap();
    assert!(again.is_empty(), "the mark is cleared, a second way out writes nothing");
}

#[test]
fn the_wheel_moves_the_window_three_rows() {
    assert_eq!(WHEEL_ROWS, 3);
    let mut store = store_of(40);
    let mut scroll = ScrollState::default();
    let (follow_top, _) = scroll.window(&mut store, 80, 10);
    assert_eq!(follow_top, 30, "the window follows the end");
    scroll.wheel(true, &mut store, 80, 10);
    let (up_top, _) = scroll.window(&mut store, 80, 10);
    assert_eq!(up_top, 27, "one notch up is three rows");
    scroll.wheel(true, &mut store, 80, 10);
    let (up_top, _) = scroll.window(&mut store, 80, 10);
    assert_eq!(up_top, 24);
    scroll.wheel(false, &mut store, 80, 10);
    let (down_top, _) = scroll.window(&mut store, 80, 10);
    assert_eq!(down_top, 27, "one notch down is three rows");
}

#[test]
fn the_wheel_follows_the_end_again_at_the_bottom() {
    let mut store = store_of(40);
    let mut scroll = ScrollState::default();
    scroll.wheel(true, &mut store, 80, 10);
    assert!(scroll.top.is_some(), "scrolled back");
    scroll.wheel(false, &mut store, 80, 10);
    assert!(scroll.top.is_none(), "the window is at the end and follows it");
}

#[test]
fn the_wheel_stops_at_the_first_row() {
    let mut store = store_of(40);
    let mut scroll = ScrollState::default();
    for _ in 0..30 {
        scroll.wheel(true, &mut store, 80, 10);
    }
    let (top, _) = scroll.window(&mut store, 80, 10);
    assert_eq!(top, 0);
}
