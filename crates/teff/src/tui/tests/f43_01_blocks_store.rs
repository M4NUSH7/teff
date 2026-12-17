//! Frozen tests of the block store: layout per width, the row cache, row lookups and `ingest`.

use std::cell::RefCell;
use std::rc::Rc;

use unicode_width::UnicodeWidthStr;

use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::{Block, Gutter, Sink, SinkRef};
use crate::tui::blocks::{Store, ingest};

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

fn line(text: &str) -> Line {
    Line::new(LineKind::Finding, vec![Span::plain(text)])
}

fn lines_block(texts: &[&str]) -> Block {
    Block::Lines(texts.iter().map(|t| line(t)).collect())
}

fn sink() -> SinkRef {
    Rc::new(RefCell::new(Sink::default()))
}

fn prose(words: usize) -> String {
    (0..words).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ")
}

fn three_blocks() -> Vec<Block> {
    vec![
        lines_block(&[&prose(40), "short"]),
        lines_block(&[&prose(90)]),
        lines_block(&["a", "b", &prose(25)]),
    ]
}

fn store_of(blocks: Vec<Block>) -> Store {
    let mut store = Store::new();
    for block in blocks {
        store.push(block);
    }
    store
}

#[test]
fn lines_block_wraps_at_each_width() {
    let text: String = ('a'..='z').cycle().take(150).collect();
    let mut store = store_of(vec![Block::Lines(vec![line(&text)])]);
    for w in WIDTHS {
        let rows = store.plain(w);
        assert!(!rows.is_empty(), "width {w}");
        for row in &rows {
            assert!(UnicodeWidthStr::width(row.as_str()) <= usize::from(w), "width {w}: {row:?}");
        }
        assert_eq!(rows.concat(), text, "width {w}");
    }
}

#[test]
fn relayout_equals_fresh_layout() {
    let mut store = store_of(three_blocks());
    let wide = store.rows(120).to_vec();
    let relaid = store.rows(60).to_vec();
    let mut fresh = store_of(three_blocks());
    assert_eq!(relaid.as_slice(), fresh.rows(60));
    assert_ne!(wide, relaid, "the two widths must differ for the check to mean anything");
}

#[test]
fn rows_are_cached_per_width() {
    let mut store = store_of(three_blocks());
    store.rows(80);
    assert_eq!(store.laid_out(), 3);
    store.rows(80);
    assert_eq!(store.laid_out(), 3);
    store.rows(60);
    assert_eq!(store.laid_out(), 6);
}

#[test]
fn push_lays_out_only_the_new_block() {
    let mut store = store_of(three_blocks());
    store.rows(80);
    let before = store.laid_out();
    store.push(lines_block(&["one more"]));
    store.rows(80);
    assert_eq!(store.laid_out(), before + 1);
}

#[test]
fn only_four_widths_are_kept() {
    let mut store = store_of(vec![lines_block(&[&prose(60)])]);
    for w in [60, 80, 100, 120, 140] {
        store.rows(w);
    }
    let before = store.laid_out();
    store.rows(60);
    assert_eq!(store.laid_out(), before + 1, "the oldest width was dropped");
    let before = store.laid_out();
    store.rows(140);
    assert_eq!(store.laid_out(), before, "the newest width is still cached");
}

#[test]
fn block_row_lookups_agree() {
    // blocks of 1, 3, 2, 4 and 1 rows; every block but the first also owns the blank row above it
    let content = [1usize, 3, 2, 4, 1];
    let sizes = [1usize, 4, 3, 5, 2];
    let blocks = content
        .iter()
        .map(|n| Block::Lines((0..*n).map(|i| line(&format!("row {i}"))).collect()))
        .collect();
    let mut store = store_of(blocks);
    let starts = [0usize, 1, 5, 8, 13];
    assert_eq!(store.count(80), 15);
    for (i, start) in starts.iter().enumerate() {
        assert_eq!(store.row_of_block(80, i), *start, "block {i}");
    }
    assert_eq!(store.row_of_block(80, 5), 15);
    assert_eq!(store.row_of_block(80, 9), 15);
    let mut row = 0;
    for (i, n) in sizes.iter().enumerate() {
        for _ in 0..*n {
            assert_eq!(store.block_of_row(80, row), Some(i), "row {row}");
            row += 1;
        }
    }
    assert_eq!(store.block_of_row(80, 15), None);
}

#[test]
fn ingest_groups_plain_lines() {
    let mut store = Store::new();
    ingest(&mut store, &sink(), vec![line("a"), line("b"), line("c")]);
    assert_eq!(store.len(), 1);
    assert_eq!(store.plain(80), ["a", "b", "c"]);
}

#[test]
fn ingest_resolves_slots_in_order() {
    let shared = sink();
    let marker = shared.borrow_mut().put(LineKind::Section, Block::Shell { text: "! ls\n".into(), hidden: false });
    let mut store = Store::new();
    ingest(&mut store, &shared, vec![line("before"), marker, line("after")]);
    assert_eq!(store.len(), 3);
    let blocks = store.blocks();
    assert!(matches!(&blocks[0], Block::Lines(l) if l.len() == 1 && l[0].text() == "before"));
    assert!(matches!(&blocks[1], Block::Shell { text, hidden: false } if text == "! ls\n"));
    assert!(matches!(&blocks[2], Block::Lines(l) if l.len() == 1 && l[0].text() == "after"));
    assert!(shared.borrow().is_empty(), "every slot was taken");

    let marker = shared.borrow_mut().put(LineKind::Finding, lines_block(&["middle"]));
    let mut store = Store::new();
    ingest(&mut store, &shared, vec![line("before"), marker, line("after")]);
    assert_eq!(store.plain(80), ["before", "", "middle", "", "after"], "one blank row stands between two blocks");
    assert!(shared.borrow().is_empty());
}

#[test]
fn ingest_reads_the_gutter_from_the_marker() {
    let shared = sink();
    let marker = |first: &str, agent: Option<usize>| {
        let block = Block::Markdown { src: "text".into(), kind: LineKind::Finding, gutter: Gutter::None };
        let mut m = shared.borrow_mut().put(LineKind::Finding, block);
        m.agent = agent;
        m.spans = vec![Span::plain(first)];
        m
    };
    let header = {
        let block = Block::CodeHeader { info: "rust".into(), gutter: Gutter::None };
        let mut m = shared.borrow_mut().put(LineKind::Finding, block);
        m.agent = Some(4);
        m.spans = vec![Span::plain("\u{25cf}   ")];
        m
    };
    let lines = vec![marker("\u{25cf}   ", Some(4)), marker("    ", Some(4)), marker("\u{25cf}   ", None), header];
    let mut store = Store::new();
    ingest(&mut store, &shared, lines);
    assert!(shared.borrow().is_empty());
    let blocks = store.blocks();
    assert_eq!(blocks.len(), 4);
    assert!(matches!(&blocks[0], Block::Markdown { gutter: Gutter::Orb, .. }));
    assert!(matches!(&blocks[1], Block::Markdown { gutter: Gutter::Blank, .. }));
    assert!(matches!(&blocks[2], Block::Markdown { gutter: Gutter::None, .. }));
    assert!(matches!(&blocks[3], Block::CodeHeader { gutter: Gutter::Orb, .. }));
}

#[test]
fn no_block_field_holds_a_width() {
    let source = include_str!("../block.rs");
    let start = source.find("pub enum Block {").expect("the Block enum");
    let body = &source[start..];
    let body = &body[..body.find("\n}\n").expect("the end of the enum")];
    for token in body.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let lower = token.to_ascii_lowercase();
        assert!(!["width", "cols", "columns"].contains(&lower.as_str()), "{token:?} in Block");
    }
}
