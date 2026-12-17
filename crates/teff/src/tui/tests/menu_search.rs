//! The search box of a menu: the query keys, the steering keys, Esc clearing before it closes,
//! the local movement and the line under the title.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{Event, MenuSearch, Op};

use super::menu::{config_menu, draw};
use super::*;

fn search_menu(query: &str, count: usize) -> Event {
    Event::Menu {
        menu: "config".into(),
        title: "Settings  [all]  changed only: off".into(),
        columns: vec!["setting".into(), "value".into(), "where".into(), "key".into()],
        rows: (0..count)
            .map(|i| {
                let key = format!("k{i:02}");
                row(&key, &[&format!("Setting {i}"), "on", "default", &key])
            })
            .collect(),
        keys: vec![
            plain_key("enter", "change"),
            plain_key("tab", "changed only"),
            plain_key("left/right", "category"),
            plain_key("ctrl+g", "project/user"),
            plain_key("esc", "clear, then close"),
        ],
        footer: Some("a description".into()),
        selected: None,
        search: Some(MenuSearch { query: query.into(), hint: "type to search".into() }),
        empty: None,
        tabs: vec![],
        tab: 0,
    }
}

fn open(query: &str, count: usize) -> App {
    let mut app = app();
    app.on_event(&search_menu(query, count));
    app
}

fn ctrl(app: &mut App, c: char) -> Vec<Op> {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL), Instant::now()).ops
}

fn action(row: &str, key: &str, input: Option<&str>) -> Op {
    Op::MenuAction {
        menu: "config".into(),
        row: Some(row.into()),
        key: key.into(),
        input: input.map(str::to_owned),
    }
}

fn selected(app: &App) -> usize {
    app.menu.as_ref().expect("the menu is open").selected
}

#[test]
fn printable_keys_send_search_with_the_growing_query() {
    let mut app = open("", 5);
    assert_eq!(press(&mut app, KeyCode::Char('j')), [action("k00", "search", Some("j"))]);
    assert_eq!(press(&mut app, KeyCode::Char('u')), [action("k00", "search", Some("ju"))]);
    // a space is part of the query, not the `space` key
    assert_eq!(press(&mut app, KeyCode::Char(' ')), [action("k00", "search", Some("ju "))]);
    assert_eq!(press(&mut app, KeyCode::Char('D')), [action("k00", "search", Some("ju D"))]);
    assert!(app.menu.is_some(), "the menu stays open");
}

#[test]
fn a_query_that_came_with_the_menu_is_the_start_of_the_next_one() {
    let mut app = open("ju", 5);
    assert_eq!(press(&mut app, KeyCode::Char('d')), [action("k00", "search", Some("jud"))]);
}

#[test]
fn backspace_removes_the_last_character_and_does_nothing_on_an_empty_query() {
    let mut app = open("ju", 5);
    assert_eq!(press(&mut app, KeyCode::Backspace), [action("k00", "search", Some("j"))]);
    assert_eq!(press(&mut app, KeyCode::Backspace), [action("k00", "search", Some(""))]);
    assert!(press(&mut app, KeyCode::Backspace).is_empty(), "nothing to remove, nothing to send");
}

#[test]
fn ctrl_u_clears_the_query_and_sends_it_once() {
    let mut app = open("judge", 5);
    assert_eq!(ctrl(&mut app, 'u'), [action("k00", "search", Some(""))]);
    assert!(ctrl(&mut app, 'u').is_empty(), "already empty");
}

#[test]
fn a_change_of_the_query_starts_the_selection_at_the_first_row() {
    let mut app = open("", 5);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(selected(&app), 2);
    let ops = press(&mut app, KeyCode::Char('a'));
    assert_eq!(ops, [action("k00", "search", Some("a"))]);
    assert_eq!(selected(&app), 0, "the list starts again at its first row");
}

#[test]
fn tab_left_right_and_ctrl_g_send_their_names_with_the_selected_row() {
    let mut app = open("", 5);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Tab), [action("k01", "tab", None)]);
    assert_eq!(press(&mut app, KeyCode::Left), [action("k01", "left", None)]);
    assert_eq!(press(&mut app, KeyCode::Right), [action("k01", "right", None)]);
    assert_eq!(ctrl(&mut app, 'g'), [action("k01", "ctrl+g", None)]);
    assert!(app.menu.is_some());
}

#[test]
fn esc_clears_a_query_and_keeps_the_menu_then_the_next_esc_closes_it() {
    let mut app = open("", 5);
    type_text(&mut app, "ju");
    assert_eq!(press(&mut app, KeyCode::Esc), [action("k00", "search", Some(""))]);
    assert!(app.menu.is_some(), "the first Esc only clears the search");
    assert_eq!(press(&mut app, KeyCode::Esc), [action("k00", "esc", None)]);
    assert!(app.menu.is_none(), "the second closes it");
}

#[test]
fn esc_on_a_menu_opened_with_a_query_clears_it_first() {
    let mut app = open("judge", 5);
    assert_eq!(press(&mut app, KeyCode::Esc), [action("k00", "search", Some(""))]);
    assert!(app.menu.is_some());
}

#[test]
fn up_down_page_home_and_end_move_the_selection_here_and_send_nothing() {
    let mut app = open("", 25);
    assert!(press(&mut app, KeyCode::Up).is_empty());
    assert_eq!(selected(&app), 0, "never above the first");
    assert!(press(&mut app, KeyCode::Down).is_empty());
    assert_eq!(selected(&app), 1);
    assert!(press(&mut app, KeyCode::PageDown).is_empty());
    assert_eq!(selected(&app), 11);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(selected(&app), 21);
    press(&mut app, KeyCode::PageDown);
    assert_eq!(selected(&app), 24, "never past the last");
    press(&mut app, KeyCode::Down);
    assert_eq!(selected(&app), 24);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(selected(&app), 14);
    press(&mut app, KeyCode::Home);
    assert_eq!(selected(&app), 0);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(selected(&app), 0);
    press(&mut app, KeyCode::End);
    assert_eq!(selected(&app), 24);
    // a key sent now names the row the selection reached
    assert_eq!(press(&mut app, KeyCode::Tab), [action("k24", "tab", None)]);
}

#[test]
fn movement_in_an_empty_list_stays_at_zero() {
    let mut app = open("zzz", 0);
    for code in [KeyCode::Down, KeyCode::PageDown, KeyCode::End, KeyCode::PageUp, KeyCode::Home, KeyCode::Up] {
        assert!(press(&mut app, code).is_empty());
        assert_eq!(selected(&app), 0);
    }
    let ops = press(&mut app, KeyCode::Char('a'));
    assert_eq!(
        ops,
        [Op::MenuAction { menu: "config".into(), row: None, key: "search".into(), input: Some("zzza".into()) }]
    );
}

#[test]
fn enter_is_left_to_the_menu_and_sends_the_row() {
    let mut app = open("", 5);
    press(&mut app, KeyCode::Down);
    assert_eq!(press(&mut app, KeyCode::Enter), [action("k01", "enter", None)]);
    assert!(app.menu.is_some());
}

#[test]
fn a_menu_without_a_search_is_unchanged() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    assert!(press(&mut app, KeyCode::Char('z')).is_empty(), "a key the menu does not list does nothing");
    assert!(press(&mut app, KeyCode::Tab).is_empty());
    assert!(press(&mut app, KeyCode::Left).is_empty());
    assert!(ctrl(&mut app, 'u').is_empty());
    assert!(ctrl(&mut app, 'g').is_empty());
    press(&mut app, KeyCode::Down);
    assert_eq!(app.menu.as_ref().unwrap().selected, 1);
    assert_eq!(
        press(&mut app, KeyCode::Char(' ')),
        [Op::MenuAction { menu: "config".into(), row: Some("general.output_style".into()), key: "space".into(), input: None }]
    );
    // Esc closes at once
    assert_eq!(
        press(&mut app, KeyCode::Esc),
        [Op::MenuAction { menu: "config".into(), row: Some("general.output_style".into()), key: "esc".into(), input: None }]
    );
    assert!(app.menu.is_none());
    // and no line is drawn
    let mut app = super::app();
    app.on_event(&config_menu(None, "0.6"));
    let (_screen, rows) = draw(&app, 100, 30);
    assert!(!rows.iter().any(|r| r.starts_with("search:")), "{rows:?}");
}

#[test]
fn the_line_under_the_title_shows_the_hint_while_the_query_is_empty() {
    let app = open("", 5);
    let (_screen, rows) = draw(&app, 100, 30);
    let at = rows.iter().position(|r| r.starts_with("Settings")).expect("the title");
    assert_eq!(rows[at + 1], "search: \u{2588}type to search");
    assert!(rows[at + 2].contains("setting") && rows[at + 2].contains("where"), "the header follows: {rows:?}");
}

#[test]
fn the_line_under_the_title_shows_the_query_and_the_cursor() {
    let mut app = open("", 5);
    type_text(&mut app, "bash");
    let (_screen, rows) = draw(&app, 100, 30);
    let at = rows.iter().position(|r| r.starts_with("Settings")).expect("the title");
    assert_eq!(rows[at + 1], "search: bash\u{2588}");
    // the server's answer to the query keeps the query
    app.on_event(&search_menu("bash", 2));
    let (_screen, rows) = draw(&app, 100, 30);
    assert!(rows.iter().any(|r| r == "search: bash\u{2588}"), "{rows:?}");
}

#[test]
fn a_new_menu_of_the_same_id_with_a_query_puts_the_query_in_the_box() {
    let mut app = open("", 5);
    app.on_event(&search_menu("judge", 3));
    let (_screen, rows) = draw(&app, 100, 30);
    assert!(rows.iter().any(|r| r == "search: judge\u{2588}"), "{rows:?}");
    assert_eq!(press(&mut app, KeyCode::Char('s')), [action("k00", "search", Some("judges"))]);
}

#[test]
fn a_late_echo_never_rolls_the_search_box_back() {
    let mut app = open("", 5);
    for c in ['a', 'b', 'c'] {
        press(&mut app, KeyCode::Char(c));
    }
    // the server answers the first key after the third was typed
    app.on_event(&search_menu("a", 3));
    assert_eq!(app.menu.as_ref().and_then(|m| m.search.clone()).as_deref(), Some("abc"));
    assert_eq!(app.menu.as_ref().map(|m| m.rows.len()), Some(5), "an echo for another query leaves the rows");
    assert_eq!(press(&mut app, KeyCode::Char('d')), [action("k00", "search", Some("abcd"))]);
    // the echo of the current query updates the rows
    app.on_event(&search_menu("abcd", 2));
    assert_eq!(app.menu.as_ref().map(|m| m.rows.len()), Some(2));
    assert_eq!(app.menu.as_ref().and_then(|m| m.search.clone()).as_deref(), Some("abcd"));
}
