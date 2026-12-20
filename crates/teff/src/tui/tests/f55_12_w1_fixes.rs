//! An error of a command whose answers are rows stays an error note.

use crossterm::event::KeyCode;
use teff_core::protocol::{PermissionMode, TextKind};

use super::h43::H43;
use super::{key, started, text};
use crate::tui::block::{Block, NoteTone};

#[test]
fn a_one_line_error_after_rows_is_an_error_note_and_no_row() {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    for c in "/memory list".chars() {
        h.key(key(KeyCode::Char(c)));
    }
    h.key(key(KeyCode::Enter));
    h.event(&text(TextKind::Finding, "row-alpha 3 messages", true));
    h.event(&text(TextKind::Finding, "row-bravo 5 messages", true));
    h.event(&text(TextKind::Error, "no commit abc", true));

    let blocks = h.state.store.blocks();
    let errors = blocks
        .iter()
        .filter(|b| matches!(b, Block::Note { tone: NoteTone::Err, what, .. } if what == "no commit abc"))
        .count();
    assert_eq!(errors, 1, "one error note: {blocks:?}");
    let in_rows = blocks
        .iter()
        .any(|b| matches!(b, Block::Lines(lines) if lines.iter().any(|l| l.text().contains("no commit abc"))));
    assert!(!in_rows, "and no row: {blocks:?}");
}
