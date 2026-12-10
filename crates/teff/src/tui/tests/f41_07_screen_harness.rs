//! Frozen tests of 41-07, written in W0.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::TextKind;

use super::frames::*;
use super::text;

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn say(frames: &mut Frames, line: &str) {
    frames.event(&text(TextKind::Finding, line, true));
}

fn fill(frames: &mut Frames, count: usize) {
    for i in 0..count {
        say(frames, &format!("row {i:03}"));
    }
    frames.draw();
}

#[test]
fn widths_are_the_four_release_sizes() {
    assert_eq!(WIDTHS, [(60, 24), (80, 24), (120, 40), (200, 50)]);
}

#[test]
fn a_new_frames_draws_an_intact_frame_at_every_width() {
    let mut seen = Vec::new();
    walk_widths(|frames, (width, rows)| {
        assert_eq!(frames.size(), (width, rows));
        assert_eq!(frames.rows().len(), usize::from(rows));
        seen.push((width, rows));
    });
    assert_eq!(seen, WIDTHS);
}

#[test]
fn an_event_adds_rows_a_key_changes_the_input() {
    let mut frames = Frames::new(80, 24);
    frames.draw();
    say(&mut frames, "the assistant says hello");
    frames.draw();
    assert!(frames.rows().iter().any(|r| r.contains("the assistant says hello")), "{:?}", frames.rows());
    let input_row = |frames: &Frames| frames.rows()[24 - 3].clone();
    let typed = |row: &str| row.split('\u{203a}').nth(1).unwrap_or_default().to_string();
    assert!(!typed(&input_row(&frames)).contains('h'), "{:?}", frames.rows());
    frames.key(press(KeyCode::Char('h')));
    frames.draw();
    assert!(typed(&input_row(&frames)).contains('h'), "{:?}", frames.rows());
}

#[test]
fn key_returns_the_ops_of_the_app() {
    let mut frames = Frames::new(80, 24);
    for c in "hello".chars() {
        assert!(frames.key(press(KeyCode::Char(c))).is_empty());
    }
    assert!(!frames.key(press(KeyCode::Enter)).is_empty());
    assert!(frames.key(press(KeyCode::Esc)).is_empty());
}

#[test]
fn writes_counts_emulator_writes() {
    let mut frames = Frames::new(80, 24);
    frames.draw();
    frames.key(press(KeyCode::Char('x')));
    let before = frames.writes();
    frames.draw();
    assert!(frames.writes() > before, "a draw writes at least one frame");
    let idle = frames.writes();
    assert_eq!(frames.writes(), idle, "nothing drawn, nothing written");
}

#[test]
fn scrollback_len_counts_rows_past_the_screen() {
    let scrolled = |width: u16, rows: u16| {
        let mut frames = Frames::new(width, rows);
        fill(&mut frames, 100);
        frames.scrollback_len()
    };
    assert!(scrolled(80, 24) > 0);
    assert!(scrolled(200, 50) < scrolled(60, 24));
}

#[test]
fn a_resize_between_frames_keeps_every_frame_intact() {
    let mut frames = Frames::new(60, 24);
    fill(&mut frames, 100);
    assert_intact(&frames, "before the walk");
    resize_walk(&mut frames, "walk");
    assert_eq!(frames.size(), (60, 24));
    let rows = frames.rows();
    let newest = rows[..24 - 4].iter().rev().find(|r| !r.is_empty());
    assert!(newest.is_some_and(|r| r.contains("row 099")), "the newest line ends the stream above the input box: {rows:?}");
    assert_intact(&frames, "after the walk");
}

#[test]
#[should_panic(expected = "wide-frame-probe")]
fn assert_intact_fails_on_a_wide_row() {
    let mut frames = Frames::new(120, 40);
    frames.draw();
    // the frame was drawn for 120 columns and is now shown on 60, with no redraw
    frames.resize(60, 24);
    assert_intact(&frames, "wide-frame-probe");
}
