//! Frozen tests of `!` shell runs and section rules in block mode: text in the block, ruled to the width.

use teff_core::protocol::{OutputStyle, TextKind};
use teff_core::user_shell::HIDDEN;
use unicode_width::UnicodeWidthStr;

use super::text;
use crate::transcript::shell_blocks::{section_rows, shell_rows};
use crate::transcript::{Builder, Line, LineKind, Style};
use crate::tui::block::Block;

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

const RUN: &str = "! echo hi\nexit 0\nhi\n";

fn width_of(line: &Line) -> usize {
    UnicodeWidthStr::width(line.text().as_str())
}

fn inline(kind: TextKind, body: &str, width: u16) -> Vec<Line> {
    let mut b = Builder::new(OutputStyle::Efficient);
    b.set_width(width);
    b.push(&text(kind, body, true))
}

fn block_builder() -> (Builder, crate::tui::block::SinkRef) {
    let mut b = Builder::new(OutputStyle::Efficient);
    let sink = b.enable_sink();
    (b, sink)
}

/// The words of the rows without the exit header: the block keeps the code elsewhere, the frame is not compared.
fn words(rows: &[Line]) -> Vec<String> {
    let all: Vec<String> = rows.iter().flat_map(|l| l.text().split_whitespace().map(str::to_owned).collect::<Vec<_>>()).collect();
    let mut kept = Vec::new();
    let mut at = 0;
    while at < all.len() {
        if all[at] == "exit" && all.get(at + 1).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())) {
            at += 2;
        } else {
            kept.push(all[at].clone());
            at += 1;
        }
    }
    kept
}

#[test]
fn shell_rows_equal_inline_at_four_widths() {
    for w in WIDTHS {
        let rows = shell_rows(RUN, false, w);
        assert!(rows.len() >= 2, "command and output at {w}: the block draws its own bar, the rule is inline only");
        assert_eq!(words(&rows), words(&inline(TextKind::Shell, RUN, w)[1..]), "the text of the rows at width {w}");
        let masked = shell_rows(RUN, true, w);
        assert_eq!(words(&masked), words(&inline(TextKind::ShellMasked, RUN, w)[1..]), "masked at width {w}");
        let section = section_rows("files", w);
        assert_eq!(section, inline(TextKind::Section, "files", w), "section at width {w}");
    }
}

#[test]
fn rule_follows_the_width() {
    for w in WIDTHS {
        // the rule is the first inline row; the block's rows start at the command
        assert_eq!(shell_rows(RUN, false, w)[0].text(), "! echo hi");
        let rows = inline(TextKind::Shell, RUN, w);
        let first = &rows[0];
        let text = first.text();
        assert!(text.starts_with("\u{2500}\u{2500} shell \u{2500}"), "{text:?}");
        assert!(text[text.find("shell").unwrap() + 6..].chars().all(|c| c == '\u{2500}' || c == ' '));
        assert_eq!(width_of(first), usize::from(w));
        assert_eq!(first.kind, LineKind::Section);
        assert!(first.spans.iter().any(|s| s.style == Style::Shell));
    }
}

#[test]
fn masked_block_ends_with_the_label() {
    let masked = shell_rows(RUN, true, 80);
    let last = masked.last().unwrap();
    assert_eq!(last.text(), HIDDEN);
    assert!(last.spans.iter().all(|s| s.style == Style::Shell));
    let ends_with_label = format!("! echo hi\nexit 0\n{HIDDEN}\n");
    let plain = shell_rows(&ends_with_label, false, 80);
    assert!(plain.len() >= 2, "the body rows, no extra label");
    assert_eq!(plain.iter().filter(|l| l.text() == HIDDEN).count(), 1);
    assert_eq!(plain.last().unwrap().spans[0].style, Style::Plain);
}

#[test]
fn shell_text_waits_for_done() {
    let (mut b, sink) = block_builder();
    assert!(b.shell_text(TextKind::Shell, "a", false).is_empty());
    let out = b.shell_text(TextKind::Shell, "b\n", true);
    assert_eq!(out.len(), 1);
    assert!(out[0].slot.is_some());
    match sink.borrow_mut().take(out[0].slot.unwrap()) {
        Some(Block::Shell { text, hidden }) => assert_eq!((text.as_str(), hidden), ("ab\n", false)),
        other => panic!("not a shell block: {other:?}"),
    }
}

#[test]
fn blank_block_gives_nothing() {
    let (mut b, sink) = block_builder();
    assert!(b.shell_text(TextKind::Shell, "   ", true).is_empty());
    assert!(b.shell_text(TextKind::Section, " \n", true).is_empty());
    assert!(sink.borrow().is_empty());
}

#[test]
fn section_block_is_ruled_to_the_width() {
    for w in WIDTHS {
        let rows = section_rows("files", w);
        assert_eq!(rows.len(), 1);
        let text = rows[0].text();
        assert!(text.starts_with("\u{2500}\u{2500} files \u{2500}"), "{text:?}");
        assert_eq!(width_of(&rows[0]), usize::from(w));
    }
}

#[test]
fn kinds_pick_the_right_block() {
    let (mut b, sink) = block_builder();
    let mut take = |kind: TextKind, body: &str| {
        let out = b.shell_text(kind, body, true);
        assert_eq!(out.len(), 1, "{kind:?}");
        assert_eq!(out[0].kind, LineKind::Section);
        sink.borrow_mut().take(out[0].slot.unwrap())
    };
    assert!(matches!(take(TextKind::Shell, RUN), Some(Block::Shell { hidden: false, .. })));
    assert!(matches!(take(TextKind::ShellMasked, RUN), Some(Block::Shell { hidden: true, .. })));
    match take(TextKind::Section, "  files \n") {
        Some(Block::Section { title }) => assert_eq!(title, "files"),
        other => panic!("not a section block: {other:?}"),
    }
}
