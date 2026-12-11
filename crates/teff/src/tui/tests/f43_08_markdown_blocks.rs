//! Frozen tests of markdown in block mode: source and fence headers as blocks, laid out per width.

use teff_core::protocol::{OutputStyle, TextKind};
use unicode_width::UnicodeWidthStr;

use super::text;
use crate::transcript::md_blocks::{header_lines, lines};
use crate::transcript::{Builder, Line, LineKind, Span};
use crate::tui::block::{Block, SinkRef};

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

const PROSE: &str = "First paragraph with a [link](https://example.com/a/rather/long/path) and enough words to wrap at the narrow widths of the screen.\n\n- item one of the list\n- item two of the list with a few more words in it\n\nSecond paragraph, short.\n";

const FENCED: &str = "Before the code.\n\n```rust src/a.rs\nfn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\nfn e() {}\nfn f() {}\n```\n\nAfter the code, with enough words to need a second row at sixty columns.\n";

/// What block mode produced, in order, with the blocks taken out of the sink.
#[derive(Debug, PartialEq)]
enum Piece {
    Row(Vec<Span>),
    Prose(String, LineKind),
    Header(String),
}

fn block_builder() -> (Builder, SinkRef) {
    let mut b = Builder::new(OutputStyle::Efficient);
    let sink = b.enable_sink();
    (b, sink)
}

fn pieces(out: &[Line], sink: &SinkRef) -> Vec<Piece> {
    out.iter()
        .map(|l| match l.slot {
            None => Piece::Row(l.spans.clone()),
            Some(id) => match sink.borrow_mut().take(id) {
                Some(Block::Markdown { src, kind, .. }) => Piece::Prose(src, kind),
                Some(Block::CodeHeader { info, .. }) => Piece::Header(info),
                other => panic!("unexpected slot content {other:?}"),
            },
        })
        .collect()
}

/// The rows of `pieces` at `width`, laid out with the port functions.
fn render(pieces: &[Piece], width: u16) -> Vec<Vec<Span>> {
    pieces
        .iter()
        .flat_map(|p| match p {
            Piece::Row(spans) => vec![spans.clone()],
            Piece::Prose(src, kind) => lines(src, *kind, width).into_iter().map(|l| l.spans).collect(),
            Piece::Header(info) => header_lines(info, width).into_iter().map(|l| l.spans).collect(),
        })
        .collect()
}

fn whole(kind: TextKind, src: &str) -> Vec<Piece> {
    let (mut b, sink) = block_builder();
    let out = b.push(&text(kind, src, true));
    pieces(&out, &sink)
}

fn inline(kind: TextKind, src: &str, width: u16) -> Vec<Vec<Span>> {
    let mut b = Builder::new(OutputStyle::Efficient);
    b.set_width(width);
    b.push(&text(kind, src, true)).into_iter().map(|l| l.spans).collect()
}

#[test]
fn layout_of_prose_equals_inline_at_four_widths() {
    let produced = whole(TextKind::Finding, PROSE);
    for w in WIDTHS {
        let rows = render(&produced, w);
        assert!(rows.len() > 4, "width {w}");
        assert_eq!(rows, inline(TextKind::Finding, PROSE, w), "width {w}");
    }
}

#[test]
fn fenced_code_equals_inline_at_four_widths() {
    let produced = whole(TextKind::Finding, FENCED);
    assert!(produced.iter().any(|p| matches!(p, Piece::Header(_))));
    for w in WIDTHS {
        let rows = render(&produced, w);
        assert_eq!(rows, inline(TextKind::Finding, FENCED, w), "width {w}");
    }
}

#[test]
fn stream_in_chunks_equals_one_chunk() {
    let source = format!("{PROSE}\n{FENCED}");
    let expected = whole(TextKind::Finding, &source);
    let chars: Vec<char> = source.chars().collect();
    let (mut b, sink) = block_builder();
    let mut out = Vec::new();
    for chunk in chars.chunks(7) {
        let delta: String = chunk.iter().collect();
        out.extend(b.push(&text(TextKind::Finding, &delta, false)));
    }
    out.extend(b.push(&text(TextKind::Finding, "", true)));
    assert_eq!(pieces(&out, &sink), expected);
}

#[test]
fn unclosed_fence_at_done_is_closed() {
    let (mut b, sink) = block_builder();
    let out = b.push(&text(TextKind::Finding, "```rust src/a.rs\nlet a = 1;\nlet b = 2;", true));
    let seen = pieces(&out, &sink);
    assert_eq!(seen.iter().filter(|p| matches!(p, Piece::Header(_))).count(), 1);
    let code: Vec<String> = seen
        .iter()
        .filter_map(|p| match p {
            Piece::Row(spans) => Some(spans.iter().map(|s| s.text.as_str()).collect()),
            _ => None,
        })
        .collect();
    assert!(code.iter().any(|r| r.contains("let a = 1;")), "{code:?}");
    assert!(code.iter().any(|r| r.contains("let b = 2;")), "{code:?}");
}

#[test]
fn blocks_hold_source_not_rows() {
    let para = "lorem ipsum ".repeat(24) + "dolor sit am";
    assert_eq!(para.len(), 300);
    let (mut b, sink) = block_builder();
    let out = b.push(&text(TextKind::Finding, &para, true));
    assert_eq!(out.len(), 1);
    assert!(out[0].slot.is_some());
    assert!(out[0].spans.is_empty(), "the marker carries no rows");
    match sink.borrow_mut().take(out[0].slot.unwrap()) {
        Some(Block::Markdown { src, .. }) => assert_eq!(src.trim_end(), para),
        other => panic!("not a markdown block: {other:?}"),
    }
}

#[test]
fn header_lines_follow_the_width() {
    for w in WIDTHS {
        let rows = header_lines("rust src/a.rs", w);
        assert_eq!(rows.len(), 1, "width {w}");
        let text = rows[0].text();
        assert_eq!(UnicodeWidthStr::width(text.as_str()), usize::from(w), "width {w}: {text:?}");
        assert!(text.contains("src/a.rs"), "{text:?}");
        assert!(text.ends_with("rust"), "the language sits at the right edge: {text:?}");
    }
}

#[test]
fn open_line_is_unchanged_in_block_mode() {
    let (mut b, _sink) = block_builder();
    let mut plain = Builder::new(OutputStyle::Efficient);
    let delta = text(TextKind::Finding, "pending words", false);
    assert!(b.push(&delta).is_empty());
    plain.push(&delta);
    assert_eq!(b.live(), Some("pending words"));
    assert_eq!(b.live(), plain.live());
    let open = b.open_line().expect("an open line");
    assert_eq!(open.text(), "pending words");
    assert_eq!(Some(open), plain.open_line());
}

#[test]
fn question_kind_is_kept() {
    let (mut b, sink) = block_builder();
    let out = b.push(&text(TextKind::Question, "Which file should change?\n\nOr this one?\n", true));
    assert!(out.iter().all(|l| l.kind == LineKind::Question));
    let seen = pieces(&out, &sink);
    let prose: Vec<&LineKind> = seen
        .iter()
        .filter_map(|p| match p {
            Piece::Prose(_, kind) => Some(kind),
            _ => None,
        })
        .collect();
    assert_eq!(prose, [&LineKind::Question, &LineKind::Question]);
    assert!(out.iter().any(|l| l.slot.is_some()));
}

#[test]
fn gap_rows_separate_units() {
    let (mut b, sink) = block_builder();
    let out = b.push(&text(TextKind::Finding, "first\n\nsecond\n", true));
    assert_eq!(out.len(), 3, "{out:?}");
    assert!(out[0].slot.is_some(), "no gap before the first unit");
    assert!(out[1].slot.is_none() && out[1].spans.is_empty(), "a blank row between");
    assert!(out[2].slot.is_some());
    let seen = pieces(&out, &sink);
    assert_eq!(seen[1], Piece::Row(Vec::new()));
}
