//! Tests of the last picture fixes: the help key column, the model columns and mark, the context row and cache share.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use teff_core::protocol::{BarPart, Event, MenuKey, MenuRow, MenuTab, RowMark, StatsSpan, StatsTone, StatsView, StatsViewLine};

use super::{plain_key, row as menu_row};
use crate::tui::menu::MenuState;
use crate::tui::select::{self, SelectState};
use crate::tui::stats_view;

// ---- drawing ----

fn menu_of(id: &str, title: &str, rows: Vec<MenuRow>, keys: Vec<MenuKey>, tabs: &[&str]) -> MenuState {
    let tabs = tabs.iter().map(|label| MenuTab { label: (*label).to_owned(), run: format!("{id} {label}") }).collect();
    let event = Event::Menu {
        menu: id.into(),
        title: title.into(),
        columns: Vec::new(),
        rows,
        keys,
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs,
        tab: 0,
    };
    MenuState::from_event(&event).expect("an Event::Menu gives a menu")
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect()
}

fn draw_menu(menu: &MenuState, w: u16, h: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, &SelectState::default())).unwrap();
    rows_of(terminal.backend().buffer())
}

fn dim_row(key: &str, text: &str) -> MenuRow {
    MenuRow { dim: true, ..menu_row(key, &[text]) }
}

fn indent_of(row: &str) -> usize {
    row.chars().count() - row.trim_start().chars().count()
}

// ---- behaviour 1: the keys of help ----

/// A heading and the keys under it.
type Group = (&'static str, &'static [(&'static str, &'static str)]);

fn key_rows() -> Vec<MenuRow> {
    let groups: [Group; 4] = [
        ("Writing", &[("enter", "send"), ("alt+enter", "new line"), ("/", "commands"), ("!", "shell command"), ("\u{2191} \u{2193}", "earlier messages")]),
        ("Screen", &[("ctrl+p", "commands"), ("ctrl+t", "activity"), ("ctrl+f", "find"), ("ctrl+y", "copy"), ("pageup pagedown", "scroll")]),
        ("Control", &[("shift+tab", "permission mode"), ("ctrl+c", "interrupt"), ("alt+1 to alt+9", "switch session")]),
        ("In every menu", &[("type", "search"), ("\u{2190} \u{2192}", "change a value"), ("enter", "choose"), ("ctrl+d", "remove"), ("tab", "next group")]),
    ];
    let mut rows: Vec<MenuRow> = Vec::new();
    for (heading, keys) in groups {
        if !rows.is_empty() {
            rows.push(dim_row(&format!("l{}", rows.len()), ""));
        }
        rows.push(dim_row(&format!("l{}", rows.len()), heading));
        for (key, what) in keys {
            rows.push(menu_row(key, &[*key, *what]));
        }
    }
    rows
}

fn help_keys() -> MenuState {
    menu_of("screen-help-keys", "Help", key_rows(), vec![plain_key("esc", "close")], &["Keys", "Commands", "Health"])
}

#[test]
fn the_description_of_a_key_starts_19_columns_after_the_key() {
    for (w, h) in [(120, 36), (188, 50)] {
        let rows = draw_menu(&help_keys(), w, h);
        let row = rows.iter().find(|r| r.contains("pageup pagedown")).unwrap_or_else(|| panic!("the longest key at {w}x{h}: {rows:#?}"));
        let key_at = row.find("pageup").expect("the key");
        let what_at = row.find("scroll").expect("its description");
        assert_eq!(what_at - key_at, 19, "the longest key and four columns at {w}x{h}: {rows:#?}");
    }
}

#[test]
fn all_18_keys_stand_at_120x36_with_one_blank_row_before_the_key_row() {
    let rows = draw_menu(&help_keys(), 120, 36);
    let names: Vec<String> = key_rows().iter().filter(|r| !r.dim).map(|r| r.key.clone()).collect();
    assert_eq!(names.len(), 18);
    let listed = rows.iter().filter(|r| names.iter().any(|n| r.trim_start().strip_prefix(n.as_str()).is_some_and(|rest| rest.starts_with(' ')))).count();
    assert_eq!(listed, 18, "every key stands: {rows:#?}");
    assert!(rows.iter().all(|r| !r.contains(" more")), "no `+N more`: {rows:#?}");
    let keys_at = rows.iter().position(|r| r.contains("\u{2191}/\u{2193}")).expect("the key row");
    assert!(rows[keys_at - 1].trim().is_empty(), "one blank row before the key row: {rows:#?}");
    assert!(rows[keys_at - 2].contains("next group"), "and only one: {rows:#?}");
}

// ---- behaviours 2, 3 and 4: the models ----

const FIRST: &str = "tokenrouter/deepseek/deepseek-v4.1-flash-1017-long-context-preview";
const SECOND: &str = "tokenrouter/deepseek/deepseek-v4.1-flash-1214-long-context-preview";
const LONG: &str = "tokenrouter/deepseek/deepseek-v4.1-pro-0420-long-context-preview-with-a-very-long-name-that-goes-on-and-on-and-on-and-on-and-on-and-on-and-on";

fn model(key: &str, name: &str, window: &str, price: &str) -> MenuRow {
    MenuRow { group: Some("Sample".into()), ..menu_row(key, &[name, window, price]) }
}

fn models(first_in_use: bool) -> MenuState {
    let mut rows = vec![model("a", FIRST, "128k", "$"), model("b", SECOND, "128k", "$"), model("c", LONG, "256k", "$$")];
    if first_in_use {
        rows[0].mark = RowMark::On;
    }
    menu_of("models", "Models", rows, vec![plain_key("enter", "use"), plain_key("esc", "close")], &["Lead", "Worker", "Planner"])
}

#[test]
fn the_model_in_use_has_no_tick() {
    let rows = draw_menu(&models(true), 120, 36);
    assert!(rows.iter().any(|r| r.contains(FIRST)), "the row is there: {rows:#?}");
    assert!(rows.iter().all(|r| !r.contains('\u{2713}') && !r.contains('\u{221a}')), "no tick: {rows:#?}");
}

#[test]
fn the_window_and_the_price_stand_at_the_right_edge_at_every_size() {
    for (w, h) in [(60, 15), (80, 24), (120, 36), (188, 50)] {
        let rows = draw_menu(&models(false), w, h);
        let first = rows.iter().find(|r| r.contains("128k")).unwrap_or_else(|| panic!("a row with its window at {w}x{h}: {rows:#?}"));
        assert!(first.ends_with("128k    $"), "{w}x{h}: {first:?}");
        let long = rows.iter().find(|r| r.contains("256k")).unwrap_or_else(|| panic!("the long row at {w}x{h}: {rows:#?}"));
        assert!(long.ends_with("256k   $$"), "{w}x{h}: {long:?}");
        assert!(long.contains('\u{2026}'), "a long name is cut in the middle at {w}x{h}: {long:?}");
        assert_eq!(first.chars().count(), long.chars().count(), "the price ends in one column at {w}x{h}: {rows:#?}");
    }
}

#[test]
fn a_name_that_fits_stands_whole_at_120x36() {
    let rows = draw_menu(&models(false), 120, 36);
    for name in [FIRST, SECOND] {
        assert!(rows.iter().any(|r| r.contains(name)), "{name} whole: {rows:#?}");
    }
}

#[test]
fn a_cut_name_is_cut_in_the_middle_and_the_window_is_kept_at_80x24() {
    let rows = draw_menu(&models(false), 80, 24);
    let first = rows.iter().find(|r| r.contains("tokenrouter/dee") && r.contains("128k")).unwrap_or_else(|| panic!("the first row: {rows:#?}"));
    let cut = first.find('\u{2026}').expect("a cut sign");
    let head = &first[first.find("tokenrouter").expect("the name")..cut];
    let tail = first[cut + '\u{2026}'.len_utf8()..first.find("128k").expect("the window")].trim_end();
    assert!(FIRST.starts_with(head) && FIRST.ends_with(tail), "the ends of the name stand: {first:?}");
    assert!(tail.chars().count() >= 2 * head.chars().count(), "the first third and the rest: {first:?}");
    assert!(first.ends_with("128k    $"), "{first:?}");
}

#[test]
fn the_reading_box_at_80x24_has_the_name_then_the_window_and_the_price() {
    let rows = draw_menu(&models(false), 80, 24);
    let at = rows.iter().position(|r| r.trim() == FIRST).unwrap_or_else(|| panic!("the whole name in the reading box: {rows:#?}"));
    assert_eq!(rows[at + 1].trim(), "128k    $", "{rows:#?}");
    assert_eq!(indent_of(&rows[at + 1]), indent_of(&rows[at]) + 2, "indented by 2: {rows:#?}");
}

// ---- behaviour 8: the arrow keys on the inline screen ----

fn stats_line(key: &str, section: bool, label: &str) -> StatsViewLine {
    StatsViewLine { key: key.to_owned(), section, label: label.to_owned(), value: vec![StatsSpan { text: "1k".to_owned(), tone: StatsTone::Plain }] }
}

fn context_view() -> StatsView {
    let lines = vec![
        stats_line("context", true, "context"),
        stats_line("context.messages", false, "messages"),
        stats_line("context.tools", false, "tools"),
        stats_line("spend", true, "spend"),
        stats_line("spend.session", false, "this session"),
        stats_line("spend.budget", false, "budget of a run"),
    ];
    let bar = vec![BarPart { label: "Messages".into(), tokens: 1_000, permille: 5, tone: StatsTone::Plain }];
    StatsView { menu: "context".into(), title: "this session".into(), lines, bar, ..StatsView::default() }
}

fn down() -> KeyEvent {
    KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)
}

#[test]
fn the_arrow_keys_reach_a_context_row_on_the_inline_screen() {
    let mut view = context_view();
    stats_view::on_key_in(&mut view, down(), false);
    assert_eq!(view.selected.as_deref(), Some("context.tools"), "inline, the first line is a context row and Down moves to the next");
}

#[test]
fn the_arrow_keys_skip_the_context_rows_in_the_overlay() {
    let mut view = context_view();
    stats_view::on_key(&mut view, down());
    assert_eq!(view.selected.as_deref(), Some("spend.budget"), "the overlay starts on the spend and Down moves within it");
}
