//! Frozen tests of list rows: a command answer of several one-line texts stays on the screen as rows.

use std::time::Instant;

use crossterm::event::KeyCode;
use teff_core::protocol::{PermissionMode, TextKind};

use super::h43::H43;
use super::{key, started, text};

/// A full screen of 80x24 whose session has started.
fn screen() -> H43 {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h
}

/// Types `words` and presses enter.
fn send(h: &mut H43, words: &str) {
    for c in words.chars() {
        h.key(key(KeyCode::Char(c)));
    }
    h.key(key(KeyCode::Enter));
}

/// One one-line answer of the open command.
fn answer(h: &mut H43, line: &str) {
    h.event(&text(TextKind::Finding, line, true));
}

/// The words of the passing notice, when one stands.
fn notice(h: &H43) -> Option<String> {
    h.app.notice_of(Instant::now()).map(|(words, _)| words)
}

/// Each line is drawn once, as it was sent, on rows that follow each other in the order sent.
fn assert_rows(h: &mut H43, lines: &[&str]) {
    h.draw();
    let rows = h.rows();
    let at: Vec<usize> = lines
        .iter()
        .map(|line| {
            let found: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.contains(line)).map(|(n, _)| n).collect();
            assert_eq!(found.len(), 1, "{line:?} stands on one row: {rows:?}");
            found[0]
        })
        .collect();
    let together: Vec<usize> = (at[0]..at[0] + lines.len()).collect();
    assert_eq!(at, together, "in the order sent, with no blank line between: {rows:?}");
}

#[test]
fn three_one_line_answers_of_a_command_are_three_rows_and_no_notice() {
    let lines = ["row-alpha 3 messages", "row-bravo 5 messages", "row-charlie 8 messages"];
    let mut h = screen();
    send(&mut h, "/memory list");
    answer(&mut h, lines[0]);
    assert_eq!(notice(&h).as_deref(), Some(lines[0]), "one line is a passing notice");
    assert!(h.state.store.is_empty(), "and no row: {:?}", h.state.store.blocks());
    answer(&mut h, lines[1]);
    assert_eq!(notice(&h), None, "a second line makes rows of both");
    answer(&mut h, lines[2]);
    assert_eq!(notice(&h), None, "every later line is a row");
    assert_rows(&mut h, &lines);

    // the next command starts afresh: its one line is a notice again
    send(&mut h, "/rename billing");
    answer(&mut h, "renamed to billing");
    assert_eq!(notice(&h).as_deref(), Some("renamed to billing"));
    assert_rows(&mut h, &lines);
}

#[test]
fn a_row_is_shown_as_it_is_and_not_as_markdown() {
    let lines = ["# heading", "* star row", "- dash row", "| pipe | row |"];
    let mut h = screen();
    send(&mut h, "/memory list");
    for line in lines {
        answer(&mut h, line);
    }
    assert_eq!(notice(&h), None, "rows, not notices");
    assert_rows(&mut h, &lines);
}
