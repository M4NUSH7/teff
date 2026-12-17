//! Frozen tests of search and copy mode: matches, cycling, highlight, row selection and the clipboard call.

use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as RLine, Span as RSpan};
use unicode_width::UnicodeWidthStr;

use super::key;
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::{Block, Keyed};
use crate::tui::blocks::Store;
use crate::tui::copy::Copy;
use crate::tui::find::{Find, highlight};
use crate::tui::scroll::ScrollState;

const W: u16 = 80;
const H: u16 = 10;

fn line(text: &str) -> Line {
    Line::new(LineKind::Finding, vec![Span::plain(text)])
}

fn text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// One block of one row per text: no blank row stands between them.
fn store_of(texts: &[String]) -> Store {
    let mut store = Store::new();
    store.push(Block::Lines(texts.iter().map(|t| line(t)).collect()));
    store
}

/// `n` rows `line {i}`, with `hits` replacing the text of the rows they name.
fn rows_with(n: usize, hits: &[(usize, &str)]) -> Vec<String> {
    (0..n)
        .map(|i| {
            hits.iter()
                .find(|(row, _)| *row == i)
                .map_or_else(|| format!("line {i}"), |(_, t)| (*t).to_owned())
        })
        .collect()
}

fn type_str(find: &mut Find, s: &str, store: &mut Store, scroll: &mut ScrollState) {
    for c in s.chars() {
        assert_eq!(find.on_key(key(KeyCode::Char(c)), store, W, H, scroll), Keyed::Taken);
    }
}

fn press(find: &mut Find, code: KeyCode, store: &mut Store, scroll: &mut ScrollState) -> Keyed {
    find.on_key(key(code), store, W, H, scroll)
}

/// Three rows of `ab` at 10, 20 and 30.
fn three_hits() -> Store {
    store_of(&rows_with(100, &[(10, "xx ab xx"), (20, "yy ab yy"), (30, "zz ab zz")]))
}

fn opened() -> (Find, ScrollState) {
    let mut find = Find::default();
    find.open();
    (find, ScrollState::default())
}

#[test]
fn find_matches_rows_case_insensitively() {
    let mut store = store_of(&rows_with(
        100,
        &[(10, "say hello there"), (20, "Hello world"), (30, "HELLO hello again")],
    ));
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "HELLO", &mut store, &mut scroll);
    assert_eq!(find.at, 0);
    assert_eq!(scroll.window(&mut store, W, H), (8, false), "row 10 on the third window row");
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!(scroll.window(&mut store, W, H), (18, false), "row 20");
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!(scroll.window(&mut store, W, H), (28, false), "row 30: two hits in a row count once");
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!((find.at, scroll.window(&mut store, W, H)), (0, (8, false)), "three matches, then back to the first");
}

#[test]
fn typing_moves_to_the_first_match() {
    let mut store = store_of(&rows_with(100, &[(40, "xx ab xx"), (60, "yy ab yy")]));
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut store, &mut scroll);
    let (start, following) = scroll.window(&mut store, W, H);
    assert!(!following);
    assert_eq!(40 - start, 2, "the first match is on the third window row");

    let mut near_top = store_of(&rows_with(100, &[(1, "xx ab xx")]));
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut near_top, &mut scroll);
    assert_eq!(scroll.window(&mut near_top, W, H).0, 0, "a match among the first three rows starts the window at 0");

    let mut near_end = store_of(&rows_with(100, &[(98, "xx ab xx")]));
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut near_end, &mut scroll);
    assert_eq!(scroll.window(&mut near_end, W, H), (90, true), "never past the clamp");
}

#[test]
fn enter_and_up_cycle_with_wrap() {
    let mut store = three_hits();
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut store, &mut scroll);
    assert_eq!(find.at, 0);
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!((find.at, scroll.window(&mut store, W, H).0), (1, 18));
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!((find.at, scroll.window(&mut store, W, H).0), (2, 28));
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    assert_eq!((find.at, scroll.window(&mut store, W, H).0), (0, 8), "past the last wraps to the first");
    press(&mut find, KeyCode::Up, &mut store, &mut scroll);
    assert_eq!((find.at, scroll.window(&mut store, W, H).0), (2, 28), "up from the first wraps to the last");
    press(&mut find, KeyCode::Up, &mut store, &mut scroll);
    assert_eq!(find.at, 1);
    press(&mut find, KeyCode::Down, &mut store, &mut scroll);
    assert_eq!(find.at, 2, "down is next, like Enter");
}

#[test]
fn esc_closes_and_keeps_the_scroll() {
    let mut store = three_hits();
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut store, &mut scroll);
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    let before = scroll.window(&mut store, W, H);
    assert!(find.is_open());
    assert_eq!(press(&mut find, KeyCode::Esc, &mut store, &mut scroll), Keyed::Taken);
    assert!(!find.is_open());
    assert_eq!(scroll.window(&mut store, W, H), before);
}

#[test]
fn find_takes_every_key_while_open() {
    let mut store = three_hits();
    let (mut find, mut scroll) = opened();
    for code in [KeyCode::Char('x'), KeyCode::Left, KeyCode::Enter] {
        assert_eq!(press(&mut find, code, &mut store, &mut scroll), Keyed::Taken, "{code:?} while open");
    }
    find.close();
    assert!(!find.is_open());
    for code in [KeyCode::Char('x'), KeyCode::Left, KeyCode::Enter] {
        assert_eq!(press(&mut find, code, &mut store, &mut scroll), Keyed::Pass, "{code:?} while closed");
    }
}

#[test]
fn bar_shows_count_and_ordinal() {
    let mut store = store_of(&rows_with(
        100,
        &[(10, "ab"), (20, "ab"), (30, "ab"), (40, "ab"), (50, "ab")],
    ));
    let (mut find, mut scroll) = opened();
    type_str(&mut find, "ab", &mut store, &mut scroll);
    press(&mut find, KeyCode::Enter, &mut store, &mut scroll);
    let bar = text(&find.bar(5, W));
    assert!(bar.contains("2/5"), "{bar:?}");
    assert!(bar.starts_with("find: ab"), "{bar:?}");
    assert!(bar.contains("esc close"), "{bar:?}");
    assert!(UnicodeWidthStr::width(bar.as_str()) <= usize::from(W), "{bar:?}");
    assert!(UnicodeWidthStr::width(text(&find.bar(5, 24)).as_str()) <= 24, "cut to the width");

    let (mut none, mut scroll) = opened();
    type_str(&mut none, "zz", &mut store, &mut scroll);
    assert!(text(&none.bar(0, W)).contains("0/0"));
}

#[test]
fn highlight_reverses_only_the_match() {
    let red = Style::default().fg(Color::Red);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let mut rows = vec![RLine::from(vec![RSpan::styled("abc", red), RSpan::styled("def", bold)])];
    highlight(&mut rows, "cd");
    // (char, colour, bold, reversed) of every character
    let cells: Vec<(char, Option<Color>, bool, bool)> = rows[0]
        .spans
        .iter()
        .flat_map(|s| {
            let (fg, m) = (s.style.fg, s.style.add_modifier);
            s.content.chars().map(move |c| (c, fg, m.contains(Modifier::BOLD), m.contains(Modifier::REVERSED)))
        })
        .collect();
    let red = Some(Color::Red);
    let expected = [
        ('a', red, false, false),
        ('b', red, false, false),
        ('c', red, false, true),
        ('d', None, true, true),
        ('e', None, true, false),
        ('f', None, true, false),
    ];
    assert_eq!(cells, expected);
}

#[test]
fn resize_recomputes_matches() {
    // 14 words wrap into two rows at 60 columns and stay one at 120; the needle sits in the second row
    let long = |needle: bool| {
        let tail = if needle { "needle omega" } else { "kappa omega" };
        format!("{}{tail}", "alpha ".repeat(12))
    };
    let texts: Vec<String> = (0..40).map(|i| long(matches!(i, 10 | 20 | 30))).collect();
    let mut store = store_of(&texts);
    let (mut find, mut scroll) = opened();
    for c in "needle".chars() {
        find.on_key(key(KeyCode::Char(c)), &mut store, 120, H, &mut scroll);
    }
    let at_wide = scroll.window(&mut store, 120, H);
    assert_eq!(at_wide, (8, false), "block 10 is row 10 at 120 columns");
    find.on_key(key(KeyCode::Enter), &mut store, 60, H, &mut scroll);
    assert!(find.at < 3, "at stays in range after the resize: {}", find.at);
    let at_narrow = scroll.window(&mut store, 60, H);
    assert_eq!(at_narrow, (39, false), "match 2 is row 41 at 60 columns");
    assert_ne!(at_wide.0, at_narrow.0);
}

fn rows_of_100() -> Store {
    store_of(&(0..100).map(|i| format!("row {i}")).collect::<Vec<_>>())
}

fn pinned_at(row: usize) -> ScrollState {
    ScrollState { top: Some((0, row)) }
}

#[test]
fn copy_selects_with_v_and_copies_with_y() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clips: Vec<String> = Vec::new();
    let mut clip = |t: &str| {
        clips.push(t.to_owned());
        Ok(())
    };
    copy.open(3);
    assert!(copy.is_open());
    assert_eq!(copy.on_key(key(KeyCode::Char('v')), &mut store, W, H, &mut scroll, &mut clip), Keyed::Taken);
    assert_eq!(copy.anchor, Some(3));
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(copy.cursor, 5);
    assert_eq!(copy.on_key(key(KeyCode::Char('y')), &mut store, W, H, &mut scroll, &mut clip), Keyed::Taken);
    assert!(!copy.is_open());
    assert_eq!(clips, ["row 3\nrow 4\nrow 5"]);
}

#[test]
fn copy_without_anchor_copies_the_cursor_row() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clips: Vec<String> = Vec::new();
    let mut clip = |t: &str| {
        clips.push(t.to_owned());
        Ok(())
    };
    copy.open(4);
    copy.on_key(key(KeyCode::Char('y')), &mut store, W, H, &mut scroll, &mut clip);
    assert!(!copy.is_open());
    assert_eq!(clips, ["row 4"]);
}

#[test]
fn copy_trims_trailing_spaces() {
    let mut store = store_of(&rows_with(20, &[(0, "ab   "), (1, "cd")]));
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clips: Vec<String> = Vec::new();
    let mut clip = |t: &str| {
        clips.push(t.to_owned());
        Ok(())
    };
    copy.open(0);
    copy.on_key(key(KeyCode::Char('v')), &mut store, W, H, &mut scroll, &mut clip);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    copy.on_key(key(KeyCode::Enter), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(clips, ["ab\ncd"]);
}

#[test]
fn copy_esc_does_not_copy() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clips: Vec<String> = Vec::new();
    let mut clip = |t: &str| {
        clips.push(t.to_owned());
        Ok(())
    };
    copy.open(4);
    copy.on_key(key(KeyCode::Char('v')), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(copy.on_key(key(KeyCode::Esc), &mut store, W, H, &mut scroll, &mut clip), Keyed::Taken);
    assert!(!copy.is_open());
    assert!(clips.is_empty());
}

#[test]
fn copy_cursor_scrolls_the_window() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(50);
    let mut copy = Copy::default();
    let mut clip = |_: &str| Ok(());
    copy.open(50);
    copy.on_key(key(KeyCode::Up), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(copy.cursor, 49);
    assert_eq!(scroll.window(&mut store, W, H), (49, false), "the window follows the cursor up");

    let mut scroll = pinned_at(50);
    let mut copy = Copy::default();
    copy.open(59);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(copy.cursor, 60);
    assert_eq!(scroll.window(&mut store, W, H), (51, false), "and down");
}

#[test]
fn clip_error_keeps_the_mode_open() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clip = |_: &str| Err("no clipboard here".to_owned());
    copy.open(4);
    assert_eq!(copy.on_key(key(KeyCode::Char('y')), &mut store, W, H, &mut scroll, &mut clip), Keyed::Taken);
    assert!(copy.is_open());
    assert!(text(&copy.bar(W)).contains("no clipboard here"));
}

#[test]
fn copy_bar_text() {
    let mut store = rows_of_100();
    let mut scroll = pinned_at(0);
    let mut copy = Copy::default();
    let mut clip = |_: &str| Ok(());
    copy.open(3);
    assert_eq!(text(&copy.bar(W)).trim_end(), "copy: v select  y copy  esc cancel");
    copy.on_key(key(KeyCode::Char('v')), &mut store, W, H, &mut scroll, &mut clip);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(text(&copy.bar(W)).trim_end(), "copy: 3 rows  y copy  esc cancel");
}
