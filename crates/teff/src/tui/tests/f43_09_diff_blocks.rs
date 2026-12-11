//! Frozen tests of diffs in block mode: the two texts are the block, the rows come at layout.

use teff_core::protocol::{Event, OutputStyle, Role, ToolStatus};
use unicode_width::UnicodeWidthStr;

use super::{finished, tool};
use crate::diff::DiffInput;
use crate::transcript::diff_blocks::lines;
use crate::transcript::{Builder, LineKind};
use crate::tui::block::Block;

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

fn input(path: &str, old: &str, new: &str) -> DiffInput {
    DiffInput { path: path.into(), old: old.into(), new: new.into() }
}

fn forty_lines() -> DiffInput {
    let old: String = (0..40).map(|i| format!("line {i} has some words in it\n")).collect();
    let new = old.replace("some words", "other words");
    input("src/a.rs", &old, &new)
}

fn long_line() -> DiffInput {
    let old = format!("a\n{}\nz\n", "x".repeat(300));
    let new = format!("a\n{}\nz\n", "y".repeat(300));
    input("notes.txt", &old, &new)
}

fn diff_event(d: &DiffInput) -> Event {
    Event::Diff { path: d.path.clone(), old: d.old.clone(), new: d.new.clone() }
}

fn texts(lines: &[crate::transcript::Line]) -> Vec<String> {
    lines.iter().map(|l| l.text().trim_end().to_owned()).collect()
}

#[test]
fn diff_block_equals_inline_at_four_widths() {
    let d = forty_lines();
    for w in WIDTHS {
        let mut b = Builder::new(OutputStyle::Efficient);
        b.set_width(w);
        let inline = b.push(&diff_event(&d));
        assert!(b.take_diff().is_none(), "the inline diff must not be clipped at {w}");
        assert!(inline.len() > 40, "width {w}");
        assert_eq!(lines(&d, w), inline[1..], "width {w}");
    }
}

#[test]
fn slot_line_replaces_the_diff() {
    let mut b = Builder::new(OutputStyle::Efficient);
    let sink = b.enable_sink();
    let d = forty_lines();
    let out = b.diff_slot(&d);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, LineKind::Diff);
    let id = out[0].slot.expect("a slot");
    match sink.borrow_mut().take(id) {
        Some(Block::Diff { input }) => assert_eq!((input.path, input.old, input.new), (d.path, d.old, d.new)),
        other => panic!("not a diff block: {other:?}"),
    }
}

#[test]
fn no_live_diff_is_held() {
    let d = long_line();
    let mut inline = Builder::new(OutputStyle::Efficient);
    inline.set_width(60);
    inline.push(&diff_event(&d));
    assert!(inline.take_diff().is_some(), "the inline path holds a clipped diff");
    let mut b = Builder::new(OutputStyle::Efficient);
    b.enable_sink();
    b.set_width(60);
    b.diff_slot(&d);
    assert!(b.take_diff().is_none());
    b.push(&diff_event(&d));
    assert!(b.take_diff().is_none());
}

#[test]
fn two_diffs_keep_path_lines_between() {
    let mut b = Builder::new(OutputStyle::Efficient);
    let sink = b.enable_sink();
    b.push(&tool("c1", Role::Orchestrator, None, "edit", "a.rs"));
    b.push(&diff_event(&input("a.rs", "x\n", "y\n")));
    b.push(&diff_event(&input("b.rs", "p\n", "q\n")));
    let out = b.push(&finished("c1", ToolStatus::Ok, None));
    assert_eq!(out.len(), 5, "{:?}", texts(&out));
    assert_eq!(out[0].kind, LineKind::Status);
    assert_eq!(out[1].text(), "  a.rs");
    assert!(out[1].slot.is_none());
    assert!(out[2].slot.is_some() && out[2].kind == LineKind::Diff);
    assert_eq!(out[3].text(), "  b.rs");
    assert!(out[3].slot.is_none());
    assert!(out[4].slot.is_some() && out[4].kind == LineKind::Diff);
    let path_of = |i: usize| match sink.borrow_mut().take(out[i].slot.unwrap()) {
        Some(Block::Diff { input }) => input.path,
        other => panic!("not a diff block: {other:?}"),
    };
    assert_eq!(path_of(2), "a.rs");
    assert_eq!(path_of(4), "b.rs");
}

#[test]
fn narrow_width_gives_the_notice() {
    let rows = lines(&forty_lines(), 20);
    assert_eq!(texts(&rows), ["diff too narrow"]);
}

#[test]
fn binary_and_equal_texts_give_messages() {
    let binary = lines(&input("a.bin", "a\0b\n", "c\n"), 80);
    assert_eq!(texts(&binary), ["binary file"]);
    let equal = lines(&input("a.txt", "same\n", "same\n"), 80);
    assert_eq!(texts(&equal), ["no changes"]);
}

#[test]
fn rows_never_exceed_the_width() {
    let d = long_line();
    for w in WIDTHS {
        let rows = lines(&d, w);
        assert!(rows.len() >= 2, "width {w}");
        for row in rows {
            let text = row.text();
            assert!(UnicodeWidthStr::width(text.as_str()) <= usize::from(w), "width {w}: {text:?}");
        }
    }
}
