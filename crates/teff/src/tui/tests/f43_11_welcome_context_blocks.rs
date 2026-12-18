//! Frozen tests of the welcome box and the context grid in block mode: their inputs are the block.

use teff_core::protocol::OutputStyle;
use unicode_width::UnicodeWidthStr;

use super::context_grid::report;
use crate::transcript::intro_blocks::{context_lines, welcome_lines};
use crate::transcript::{Builder, Line, LineKind};
use crate::tui::context_grid;
use crate::tui::git::GitState;
use crate::tui::welcome::Welcome;

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

fn info() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("anthropic/sonnet-5-5:thinking".into()),
        effort: Some("high".into()),
        cwd: "/work/shop-api".into(),
        git: Some(GitState { branch: "feat/refresh-tokens".into(), ahead_behind: Some((2, 0)), changed: 3 }),
    }
}

fn texts(lines: &[Line]) -> Vec<String> {
    lines.iter().map(Line::text).collect()
}

fn sinked() -> Builder {
    let mut b = Builder::new(OutputStyle::Efficient);
    b.enable_sink();
    b
}

#[test]
fn welcome_rows_fit_at_four_widths() {
    for w in WIDTHS {
        let rows = texts(&welcome_lines(&info(), w));
        assert!(rows.len() > 3, "width {w}");
        assert!(rows[0].starts_with('\u{256d}'), "width {w}: {:?}", rows[0]);
        for row in &rows {
            assert!(UnicodeWidthStr::width(row.as_str()) <= usize::from(w), "width {w}: {row:?}");
        }
    }
}

#[test]
fn welcome_at_sixty_is_one_frame() {
    let rows = texts(&welcome_lines(&info(), 60));
    let count = |c: char| rows.iter().map(|r| r.matches(c).count()).sum::<usize>();
    assert_eq!(count('\u{256d}'), 1, "{rows:?}");
    assert_eq!(count('\u{2570}'), 1, "{rows:?}");
}

#[test]
fn welcome_relayout_has_no_stale_width() {
    let wide = welcome_lines(&info(), 200);
    let narrow = welcome_lines(&info(), 60);
    let again = welcome_lines(&info(), 60);
    assert_ne!(wide, narrow);
    assert_eq!(narrow, again);
}

#[test]
fn welcome_slot_returns_one_marker() {
    let out = sinked().welcome_slot(&info());
    assert_eq!(out.len(), 1);
    assert!(out[0].slot.is_some());
    assert_eq!(out[0].kind, LineKind::Status);
}

#[test]
fn context_slot_returns_one_marker() {
    let out = sinked().context_slot(&report());
    assert_eq!(out.len(), 1);
    assert!(out[0].slot.is_some());
}

#[test]
fn context_rows_equal_inline_at_four_widths() {
    let r = report();
    for w in WIDTHS {
        let rows = context_lines(&r, w);
        assert!(rows.len() > 10, "width {w}");
        assert_eq!(rows, context_grid::lines(&r, w), "width {w}: the rows of the inline screen");
    }
}

#[test]
fn grid_keeps_one_hundred_cells() {
    let r = report();
    for w in WIDTHS {
        let rows = texts(&context_lines(&r, w));
        let cells: Vec<usize> = rows[1..=10]
            .iter()
            .map(|row| row.chars().take(20).filter(|c| *c != ' ').count())
            .collect();
        assert_eq!(cells, [10; 10], "width {w}");
        assert_eq!(cells.iter().sum::<usize>(), 100);
    }
}
