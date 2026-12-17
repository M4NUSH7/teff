//! The fixes of review 43-W2: fresh-session sidebar, following at the end, stale copy error, notice rows.

use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;
use teff_core::protocol::{CommandInfo, Event, PermissionMode};

use super::{app, key, plan, started, turn_ended, turn_started};
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::Block;
use crate::tui::blocks::Store;
use crate::tui::copy::Copy;
use crate::tui::dialog::{self, Dialog, DialogStack};
use crate::tui::find::Find;
use crate::tui::palette;
use crate::tui::scroll::ScrollState;
use crate::tui::theme::Token;

const W: u16 = 80;
const H: u16 = 10;

fn row(text: &str) -> Block {
    Block::Lines(vec![Line::new(LineKind::Finding, vec![Span::plain(text)])])
}

/// One block of `n` rows `row {i}`: no blank row stands between them.
fn store_of(n: usize) -> Store {
    let mut store = Store::new();
    let lines = (0..n).map(|i| Line::new(LineKind::Finding, vec![Span::plain(format!("row {i}"))])).collect();
    store.push(Block::Lines(lines));
    store
}

fn bar_text(bar: &RLine<'static>) -> String {
    bar.spans.iter().map(|s| s.content.as_ref()).collect::<String>().trim_end().to_owned()
}

#[test]
fn a_fresh_session_drops_the_plan_and_the_changed_files() {
    let mut app = app();
    app.on_event(&turn_started());
    app.on_event(&plan(2, "refresh tokens"));
    app.on_event(&Event::Diff { path: "src/a.rs".into(), old: "a\n".into(), new: "b\n".into() });
    app.on_event(&turn_ended());
    assert!(app.plan.is_some());
    assert_eq!(app.changed, ["src/a.rs"]);
    let per_shell = (app.turns, app.since);

    let new = CommandInfo { name: "new".into(), summary: "x".into(), ..CommandInfo::default() };
    app.on_event(&Event::CommandList { commands: vec![new] });
    app.submit("/new".into());
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));

    assert!(app.plan.is_none(), "the old plan is gone");
    assert!(app.changed.is_empty(), "{:?}", app.changed);
    assert_eq!((app.turns, app.since), per_shell, "turns and elapsed time are per shell");
}

#[test]
fn a_match_in_the_last_screen_keeps_following() {
    let mut store = store_of(100);
    let mut scroll = ScrollState::default();
    let mut find = Find::default();
    find.open();
    for c in "row 98".chars() {
        find.on_key(key(KeyCode::Char(c)), &mut store, W, H, &mut scroll);
    }
    assert_eq!(scroll.top, None);
    for i in 100..105 {
        store.push(row(&format!("row {i}")));
    }
    // each late block stands under a blank row: 100 + 5 * 2 rows
    assert_eq!(scroll.window(&mut store, W, H), (100, true), "new rows are followed");
}

#[test]
fn a_cursor_reaching_the_last_screen_keeps_following() {
    let mut store = store_of(100);
    let mut scroll = ScrollState { top: Some((0, 89)) };
    let mut copy = Copy::default();
    let mut clip = |_: &str| Ok(());
    copy.open(98);
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(copy.cursor, 99);
    assert_eq!(scroll.top, None);
    for i in 100..105 {
        store.push(row(&format!("row {i}")));
    }
    assert_eq!(scroll.window(&mut store, W, H), (100, true), "new rows are followed");
}

#[test]
fn the_next_key_clears_a_clipboard_error() {
    let mut store = store_of(100);
    let mut scroll = ScrollState { top: Some((0, 0)) };
    let mut copy = Copy::default();
    let mut clip = |_: &str| Err("no clipboard here".to_owned());
    copy.open(4);

    copy.on_key(key(KeyCode::Char('y')), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(bar_text(&copy.bar(W)), "copy: no clipboard here");
    copy.on_key(key(KeyCode::Down), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(bar_text(&copy.bar(W)), "copy: v select  y copy  esc cancel");

    copy.on_key(key(KeyCode::Char('y')), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(bar_text(&copy.bar(W)), "copy: no clipboard here", "a failing y sets it again");
    copy.on_key(key(KeyCode::Char('v')), &mut store, W, H, &mut scroll, &mut clip);
    assert_eq!(bar_text(&copy.bar(W)), "copy: 1 rows  y copy  esc cancel");
}

#[test]
fn a_notice_keeps_blank_rows_and_indentation() {
    let rows = ["Title line", "", "  indented detail", "   ", "last"];
    let mut stack = DialogStack::default();
    stack.push(Dialog::Notice { title: "Notice".into(), rows: rows.map(String::from).to_vec() });
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|frame| dialog::draw(frame, Rect::new(0, 0, 80, 20), &stack)).unwrap();
    let buf = terminal.backend().buffer();

    // a 64 x 9 panel centred in 80 x 20 (x 8 to 71, y 5 to 13), with no border: the title row, a blank
    // row, then the five rows from y 8, 4 columns in
    let panel = palette::surface(Token::Panel).expect("tests draw in truecolor");
    assert_eq!(buf[(8, 5)].bg, panel);
    assert_eq!(buf[(71, 13)].bg, panel, "the panel grows by the blank rows");
    assert_ne!(buf[(7, 5)].bg, panel);
    assert_ne!(buf[(8, 14)].bg, panel);
    let (left, top, right) = (12, 8, 68);
    let drawn: Vec<String> = (top..top + 5)
        .map(|y| (left..right).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect();
    assert_eq!(drawn, ["Title line", "", "  indented detail", "", "last"]);
}
