//! Frozen tests of the menu overlay: the drawn rows, the keys, the search, the tabs and the controls.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use teff_core::protocol::{
    CommandInfo, CommandKind, Control, ControlKind, ControlStop, Event, MenuKey, MenuPrompt, MenuRow, MenuTab, Op,
    RowMark, StatsSpan, StatsTone, StatsView, StatsViewLine, TextKind,
};

use super::{app, plain_key, row as menu_row, screen_rows, text as text_event};
use crate::transcript::Style;
use crate::tui::activity::ActivityState;
use crate::tui::app::App;
use crate::tui::block::{Action, FooterState};
use crate::tui::cmdpalette::{self, PaletteState};
use crate::tui::dialog::{self, Dialog, DialogStack};
use crate::tui::frame::{self, FrameParts};
use crate::tui::menu::MenuState;
use crate::tui::palette;
use crate::tui::select::{self, SelectState};
use crate::tui::marks::{self, Mark};
use crate::tui::space::{self, Panel, Size};
use crate::tui::theme::{Depth, Token};

// ---- keys ----

fn named(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ch(c: char) -> KeyEvent {
    named(KeyCode::Char(c))
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn alt(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)
}

fn type_text(state: &mut SelectState, menu: &mut MenuState, text: &str) {
    for c in text.chars() {
        select::on_key(state, menu, ch(c));
    }
}

fn act(menu: &str, row: &str, key: &str, input: Option<&str>) -> Op {
    Op::MenuAction { menu: menu.into(), row: Some(row.into()), key: key.into(), input: input.map(str::to_owned) }
}

// ---- menus ----

fn menu_event(id: &str, title: &str, rows: Vec<MenuRow>, keys: Vec<MenuKey>) -> Event {
    Event::Menu {
        menu: id.into(),
        title: title.into(),
        columns: vec!["name".into(), "value".into()],
        rows,
        keys,
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    }
}

fn state_of(event: &Event) -> MenuState {
    MenuState::from_event(event).expect("an Event::Menu gives a menu")
}

fn menu_of(id: &str, title: &str, rows: Vec<MenuRow>, keys: Vec<MenuKey>) -> MenuState {
    state_of(&menu_event(id, title, rows, keys))
}

fn item(key: &str, cells: &[&str]) -> MenuRow {
    menu_row(key, cells)
}

fn helped(key: &str, cells: &[&str], help: &str) -> MenuRow {
    MenuRow { help: Some(help.into()), ..item(key, cells) }
}

/// A four-row menu with help on every row and a listed `d`.
fn models_menu() -> MenuState {
    let rows = vec![
        helped("r1", &["alpha", "one"], "Pick the alpha model"),
        helped("r2", &["bravo", "two"], "Pick the bravo model"),
        helped("r3", &["charlie", "three"], "Pick the charlie model"),
        helped("r4", &["delta", "four"], "Pick the delta model"),
    ];
    menu_of("models", "Models", rows, vec![plain_key("enter", "choose"), plain_key("d", "check"), plain_key("esc", "close")])
}

fn stops(list: &[(&str, &str)]) -> Vec<ControlStop> {
    let mut out = Vec::new();
    for (value, label) in list {
        out.push(ControlStop { value: (*value).to_owned(), label: (*label).to_owned() });
    }
    out
}

fn slider(current: Option<usize>, key: &str, typed: bool) -> Control {
    Control {
        kind: ControlKind::Slider,
        stops: stops(&[("low", "low"), ("medium", "medium"), ("high", "high")]),
        current,
        recommended: Some(1),
        typed,
        key: key.into(),
    }
}

fn toggle(on: bool, key: &str) -> Control {
    Control {
        kind: ControlKind::Toggle,
        stops: stops(&[("true", "on"), ("false", "off")]),
        current: Some(usize::from(!on)),
        recommended: None,
        typed: false,
        key: key.into(),
    }
}

fn tab_list() -> Vec<MenuTab> {
    [("Waves", "workflow waves"), ("Gate", "workflow gate"), ("Git", "workflow git")]
        .iter()
        .map(|(label, run)| MenuTab { label: (*label).to_owned(), run: (*run).to_owned() })
        .collect()
}

fn tab_event(id: &str, tab: usize, rows: usize) -> Event {
    let rows: Vec<MenuRow> = (0..rows)
        .map(|i| {
            let name = format!("line {i}");
            item(&format!("{id}:{i}"), &[name.as_str(), "v"])
        })
        .collect();
    let mut event = menu_event(id, "Workflow", rows, vec![plain_key("enter", "open")]);
    if let Event::Menu { tabs, tab: at, .. } = &mut event {
        *tabs = tab_list();
        *at = tab;
    }
    event
}

// ---- drawing ----

fn draw_menu(menu: &MenuState, state: &SelectState, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, state)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_string(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| row_string(buf, y)).collect()
}

/// The first row that holds `needle`.
fn at(rows: &[String], needle: &str) -> usize {
    rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("no row holds {needle:?}: {rows:#?}"))
}

/// The column where `needle` starts in row `y`.
fn col_of(buf: &Buffer, y: usize, needle: &str) -> Option<u16> {
    let y = y as u16;
    (0..buf.area.width).find(|&x0| {
        let tail: String = (x0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        tail.starts_with(needle)
    })
}

fn cell(buf: &Buffer, x: u16, y: usize) -> &Cell {
    &buf[(x, y as u16)]
}

fn dim() -> Option<Color> {
    palette::style(Style::Dim).fg
}

fn panel() -> Color {
    palette::surface(Token::Panel).expect("the panel has a colour at this depth")
}

/// The first and last row that hold a panel or a selection background.
fn extent(buf: &Buffer) -> Option<(u16, u16)> {
    let (panel, select) = (palette::surface(Token::Panel), palette::surface(Token::Select));
    let mut found: Option<(u16, u16)> = None;
    for y in 0..buf.area.height {
        let on = (0..buf.area.width).any(|x| {
            let bg = Some(buf[(x, y)].bg);
            bg == panel || bg == select
        });
        if on {
            found = Some(match found {
                Some((first, _)) => (first, y),
                None => (y, y),
            });
        }
    }
    found
}

fn first_text_row(rows: &[String]) -> usize {
    rows.iter().position(|r| !r.is_empty()).unwrap_or_else(|| panic!("nothing is drawn: {rows:#?}"))
}

// ---- tests ----

#[test]
fn overlay_has_title_esc_search_and_keys() {
    let buf = draw_menu(&models_menu(), &SelectState::default(), 100, 30);
    let rows = rows_of(&buf);
    let title = at(&rows, "Models");
    let esc_marks: usize = rows.iter().map(|r| r.matches("esc").count()).sum();
    assert_eq!(esc_marks, 1, "esc is drawn once, in the title row: {rows:#?}");
    assert!(rows[title].contains("esc"), "esc is on the title row: {rows:#?}");
    assert_eq!(col_of(&buf, title, "Models"), Some(22), "the title stands 4 columns in: {rows:#?}");
    assert_eq!(col_of(&buf, title, "esc"), Some(75), "esc ends 4 columns from the right edge: {rows:#?}");
    let search = at(&rows, "\u{2588}");
    assert!(
        search > title + 1 && rows[title + 1..search].iter().all(String::is_empty),
        "blank rows between the title and the search row: {rows:#?}"
    );
    assert!(rows[search + 1].is_empty(), "one blank row under the search row: {rows:#?}");
    let first = at(&rows, "alpha");
    assert_eq!(first, search + 2, "the list follows the blank row: {rows:#?}");
    assert_eq!(at(&rows, "delta"), first + 3, "the four rows stand together: {rows:#?}");
    assert!(rows[first + 4].is_empty(), "one blank row under the list: {rows:#?}");
    let help = at(&rows, "Pick the alpha model");
    assert_eq!(help, first + 5, "the help row of the selected row: {rows:#?}");
    let keys = at(&rows, "choose");
    assert!(
        keys > help && keys <= help + 2 && rows[help + 1..keys].iter().all(String::is_empty),
        "the key row follows the help row: {rows:#?}"
    );
    assert!(rows[keys].contains("check"), "a listed letter is in the key row: {rows:#?}");
    let (top, bottom) = extent(&buf).expect("the overlay is painted");
    let size = Size::of(100, 30);
    assert_eq!(top, size.panel_y(bottom - top + 1), "the panel is centred on the whole screen: {rows:#?}");
}

#[test]
fn selected_row_has_bar_and_tint() {
    let buf = draw_menu(&models_menu(), &SelectState::default(), 100, 30);
    let rows = rows_of(&buf);
    let y = at(&rows, "alpha");
    let bar = col_of(&buf, y, "\u{2503}").unwrap_or_else(|| panic!("the selected row has a bar: {:?}", rows[y]));
    assert_eq!(Some(cell(&buf, bar, y).fg), palette::style(Style::Path).fg, "the bar is Path");
    let tint = palette::surface(Token::Select).expect("the selection has a colour at this depth");
    let name = col_of(&buf, y, "alpha").expect("the name is drawn");
    let width = Size::of(100, 30).panel_w(Panel::Small);
    let left = (100 - width) / 2;
    assert_eq!(bar, left + space::ROW_BAR, "the bar stands in the first column of the panel: {rows:#?}");
    assert_eq!(name, left + space::ROW_TEXT, "the text stands in the text column of the panel: {rows:#?}");
    for x in left + space::ROW_TINT..left + width {
        assert_eq!(cell(&buf, x, y).bg, tint, "column {x} of the selected row has the Select background over the full panel");
    }
    let other = at(&rows, "bravo");
    assert!(col_of(&buf, other, "\u{2503}").is_none(), "only the selected row has a bar: {rows:#?}");
    assert_eq!(cell(&buf, name, other).bg, panel(), "the other rows stay on the panel");
    let none = palette::selected_at(Depth::None);
    assert!(none.add_modifier.contains(Modifier::REVERSED), "without colour the selected row is reversed");
    assert_eq!(palette::surface_at(Token::Select, Depth::None), None, "without colour there is no tint");
}

fn grouped(key: &str, name: &str, group: &str) -> MenuRow {
    MenuRow { group: Some(group.into()), ..item(key, &[name]) }
}

fn grouped_menu() -> MenuState {
    let rows = vec![
        grouped("c1", "anthropic", "Connected"),
        grouped("c2", "openai", "Connected"),
        grouped("a1", "groq", "Available"),
        grouped("a2", "mistral", "Available"),
        grouped("a3", "xai", "Available"),
        grouped("o1", "ollama", "Other"),
    ];
    menu_of("grouped", "Providers", rows, vec![plain_key("enter", "open")])
}

#[test]
fn groups_keep_order_and_are_skipped() {
    let mut menu = grouped_menu();
    let mut state = SelectState::default();
    assert_eq!(select::shown(&menu, &state), [0, 1, 2, 3, 4, 5], "the groups in the order they first appear");
    let buf = draw_menu(&menu, &state, 100, 30);
    let rows = rows_of(&buf);
    let heads: Vec<usize> = ["Connected", "Available", "Other"].iter().map(|g| at(&rows, g)).collect();
    assert!(heads[0] < heads[1] && heads[1] < heads[2], "the headings in order: {rows:#?}");
    for head in &heads {
        assert!(rows[head - 1].is_empty(), "a blank row before a heading: {rows:#?}");
    }
    let x = col_of(&buf, heads[0], "Connected").expect("the heading is drawn");
    assert_eq!(Some(cell(&buf, x, heads[0]).fg), dim(), "a heading is dim");
    assert!(cell(&buf, x, heads[0]).modifier.contains(Modifier::BOLD), "and bold");
    menu.selected = 1;
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    assert_eq!(menu.selected, 2, "Down from the last row of a group lands on the first of the next");
    for expected in [3, 4, 5] {
        select::on_key(&mut state, &mut menu, named(KeyCode::Down));
        assert_eq!(menu.selected, expected);
    }
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    assert_eq!(menu.selected, 0, "Down wraps at the end");
    select::on_key(&mut state, &mut menu, named(KeyCode::Up));
    assert_eq!(menu.selected, 5, "Up wraps at the start");
    menu.selected = 2;
    select::on_key(&mut state, &mut menu, named(KeyCode::Up));
    assert_eq!(menu.selected, 1, "Up from the first row of a group lands on the last of the one before");
}

#[test]
fn values_stand_in_one_column() {
    let rows = vec![
        item("r1", &["alpha", "on"]),
        item("r2", &["bravo-two", "medium"]),
        MenuRow { mark: RowMark::On, ..item("r3", &["charlie", "anthropic/model"]) },
        MenuRow { changed: true, ..item("r4", &["delta-delta", "off"]) },
    ];
    let menu = menu_of("values", "Values", rows, vec![plain_key("enter", "open")]);
    let buf = draw_menu(&menu, &SelectState::default(), 100, 30);
    let screen = rows_of(&buf);
    let lines: Vec<usize> = ["alpha", "bravo-two", "charlie", "delta-delta"].iter().map(|n| at(&screen, n)).collect();
    for (y, name) in lines.iter().zip(["alpha", "bravo-two", "charlie", "delta-delta"]) {
        assert_eq!(col_of(&buf, *y, name), Some(22), "{name} stands 4 columns in: {screen:#?}");
    }
    let starts: Vec<u16> = lines
        .iter()
        .zip(["on", "medium", "anthropic/model", "off"])
        .map(|(y, value)| col_of(&buf, *y, value).unwrap_or_else(|| panic!("{value} is drawn: {screen:#?}")))
        .collect();
    assert!(starts.windows(2).all(|w| w[0] == w[1]), "the values start in one column: {starts:?}");
    assert!(starts[0] >= 34, "after the longest name: {starts:?}");
    assert!(starts[0] + 15 <= 78, "inside the right inset: {starts:?}");
    assert_eq!(Some(cell(&buf, starts[1], lines[1]).fg), dim(), "a value is dim");
    assert_eq!(cell(&buf, 22, lines[1]).fg, Color::Reset, "the first cell is plain");
    let (tick, _) = marks::mark(Mark::Chosen, false);
    let mark_x = 18 + space::ROW_MARK;
    assert_eq!(col_of(&buf, lines[2], tick), Some(mark_x), "a mark stands in the mark column, a blank column before the text");
    assert_eq!(cell(&buf, mark_x + 1, lines[2]).symbol(), " ", "a blank column follows the mark");
    assert_eq!(
        Some(cell(&buf, mark_x, lines[2]).fg),
        palette::style(Style::Ok).fg,
        "an `On` mark is Ok"
    );
    let (dot, _) = marks::mark(Mark::Changed, false);
    assert_eq!(col_of(&buf, lines[3], dot), Some(mark_x), "a changed row has a dot in the mark column: {screen:#?}");
    assert_eq!(Some(cell(&buf, mark_x, lines[3]).fg), palette::style(Style::Warn).fg, "the dot is Warn");
    assert!(cell(&buf, starts[3], lines[3]).modifier.contains(Modifier::BOLD), "the value of a changed row is bold");
}

#[test]
fn filter_ranks_the_first_cell_first() {
    let rows = vec![
        item("fuzzy", &["a bit pink"]),
        item("other", &["zeta", "has a map"]),
        item("contains", &["grape"]),
        item("word", &["big apple"]),
        item("start-a", &["apricot"]),
        item("start-b", &["APPLE pie"]),
        item("none", &["zzz", "none"]),
    ];
    let menu = menu_of("rank", "Rank", rows, vec![plain_key("enter", "open")]);
    let state = SelectState { query: "ap".into(), ..SelectState::default() };
    assert_eq!(
        select::shown(&menu, &state),
        [4, 5, 3, 2, 1, 0],
        "first cell starts, a word starts, first cell contains, another cell contains, letters in order; ties keep the menu's order"
    );
}

#[test]
fn filter_flattens_the_groups() {
    let rows = vec![
        grouped("p1", "alpha", "Connected"),
        grouped("p2", "apex", "Connected"),
        grouped("p3", "also", "Available"),
        grouped("p4", "amber", "Available"),
    ];
    let menu = menu_of("flat", "Pick", rows, vec![plain_key("enter", "open")]);
    let before = rows_of(&draw_menu(&menu, &SelectState::default(), 100, 30));
    assert!(before.iter().any(|r| r.trim() == "Connected"), "a heading while nothing is typed: {before:#?}");
    let state = SelectState { query: "a".into(), ..SelectState::default() };
    let rows = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(rows.iter().all(|r| r.trim() != "Connected" && r.trim() != "Available"), "no heading while a query is typed: {rows:#?}");
    assert!(rows[at(&rows, "alpha")].contains("Connected"), "the group is the hint: {rows:#?}");
    assert!(rows[at(&rows, "amber")].contains("Available"), "the group is the hint: {rows:#?}");
}

#[test]
fn no_match_says_so() {
    let mut menu = models_menu();
    let mut state = SelectState { query: "zzz".into(), ..SelectState::default() };
    let rows = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(rows.iter().any(|r| r.contains("No match for \"zzz\"")), "{rows:#?}");
    let reaction = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(reaction.op, None, "Enter sends nothing when nothing is shown");
    assert!(!reaction.close);
}

#[test]
fn typing_a_listed_letter_searches() {
    let rows = vec![
        item("r1", &["alpha"]),
        item("r2", &["bravo"]),
        item("r3", &["delta"]),
        item("r4", &["dusk"]),
    ];
    let keys = vec![plain_key("d", "check"), plain_key("space", "toggle")];
    let mut menu = menu_of("search", "Search", rows.clone(), keys.clone());
    let mut state = SelectState::default();
    let reaction = select::on_key(&mut state, &mut menu, ch('d'));
    assert_eq!(reaction.op, None, "a listed letter is typed, not sent");
    assert!(!reaction.close);
    assert_eq!(state.query, "d");
    assert_eq!(select::shown(&menu, &state), [2, 3], "the list is filtered");
    let screen = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(screen.iter().any(|r| r.contains("delta")) && !screen.iter().any(|r| r.contains("alpha")), "{screen:#?}");
    let typed = select::on_key(&mut state, &mut menu, ch(' '));
    assert_eq!(typed.op, None, "space is a letter once a query is typed");
    assert_eq!(state.query, "d ");
    let mut fresh = menu_of("search", "Search", rows, keys);
    let mut empty = SelectState::default();
    let sent = select::on_key(&mut empty, &mut fresh, ch(' '));
    assert_eq!(sent.op, Some(act("search", "r1", "space", None)), "space acts while the query is empty");
    assert!(empty.query.is_empty());
}

#[test]
fn ctrl_letter_sends_the_plain_key() {
    let rows = vec![item("r1", &["alpha", "one"])];
    let keys = vec![
        plain_key("enter", "open"),
        plain_key("d", "check"),
        plain_key("c", "customize"),
        plain_key("s", "save"),
        plain_key("S", "save global"),
        plain_key("ctrl+g", "graph"),
    ];
    let mut menu = menu_of("chords", "Chords", rows, keys);
    let mut state = SelectState::default();
    let cases = [
        (ctrl('d'), "d"),
        (alt('c'), "c"),
        (ctrl('s'), "s"),
        (alt('s'), "S"),
        (ctrl('g'), "ctrl+g"),
    ];
    for (press, key) in cases {
        let reaction = select::on_key(&mut state, &mut menu, press);
        assert_eq!(reaction.op, Some(act("chords", "r1", key, None)), "{press:?} sends {key}");
        assert!(!reaction.close);
    }
    assert!(state.query.is_empty(), "a chord is never typed");
    // every letter key of today's menus stays reachable
    for letter in ['a', 'd', 'e', 'f', 'k', 'n', 'p', 'r', 's', 't', 'v', 'w', 'x', 'y'] {
        let name = letter.to_string();
        let mut menu = menu_of(
            "letters",
            "Letters",
            vec![item("r1", &["alpha"])],
            vec![plain_key("enter", "open"), plain_key(&name, "go")],
        );
        let reaction = select::on_key(&mut SelectState::default(), &mut menu, ctrl(letter));
        assert_eq!(reaction.op, Some(act("letters", "r1", &name, None)), "ctrl+{letter} sends {letter}");
    }
    for letter in ['c', 'h', 'i', 'j', 'm', 'u'] {
        let name = letter.to_string();
        let mut menu = menu_of(
            "letters",
            "Letters",
            vec![item("r1", &["alpha"])],
            vec![plain_key("enter", "open"), plain_key(&name, "go")],
        );
        let reaction = select::on_key(&mut SelectState::default(), &mut menu, alt(letter));
        assert_eq!(reaction.op, Some(act("letters", "r1", &name, None)), "alt+{letter} sends {letter}");
    }
}

#[test]
fn removal_needs_two_presses() {
    let rows = vec![item("r1", &["alpha", "one"]), item("r2", &["bravo", "two"])];
    let mut menu = menu_of("rm", "Remove", rows.clone(), vec![plain_key("enter", "open"), plain_key("d", "remove")]);
    let mut state = SelectState::default();
    let first = select::on_key(&mut state, &mut menu, ctrl('d'));
    assert_eq!(first.op, None, "the first press sends nothing");
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    let warn = at(&screen, "again to remove");
    assert!(screen[warn].contains("press "), "the text of the first press: {screen:#?}");
    let x = col_of(&buf, warn, "press").expect("the text is drawn");
    assert_eq!(Some(cell(&buf, x, warn).fg), palette::style(Style::Warn).fg, "the text is Warn");
    let second = select::on_key(&mut state, &mut menu, ctrl('d'));
    assert_eq!(second.op, Some(act("rm", "r1", "d", None)), "the second press sends");
    let again = select::on_key(&mut state, &mut menu, ctrl('d'));
    assert_eq!(again.op, None, "the next press is a first press again");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    assert!(
        !rows_of(&draw_menu(&menu, &state, 100, 30)).iter().any(|r| r.contains("again to")),
        "another key cancels the text"
    );
    let after = select::on_key(&mut state, &mut menu, ctrl('d'));
    assert_eq!(after.op, None, "after a cancel the next press is a first press");
    for label in ["delete", "remove", "clear", "disconnect"] {
        let mut menu = menu_of("rm", "Remove", rows.clone(), vec![plain_key("enter", "open"), plain_key("d", label)]);
        let reaction = select::on_key(&mut SelectState::default(), &mut menu, ctrl('d'));
        assert_eq!(reaction.op, None, "{label} needs a second press");
    }
}

#[test]
fn add_is_also_a_row() {
    let add = MenuPrompt { label: "command or URL".into(), ..MenuPrompt::default() };
    let edit = MenuPrompt { label: "edit {cell:0}".into(), initial: "{cell:1}".into(), ..MenuPrompt::default() };
    let keys = vec![
        MenuKey { key: "a".into(), label: "add".into(), prompt: Some(add) },
        MenuKey { key: "e".into(), label: "edit".into(), prompt: Some(edit) },
    ];
    let rows = vec![item("r1", &["alpha", "one"]), item("r2", &["bravo", "two"])];
    let mut menu = menu_of("adds", "Servers", rows, keys);
    let mut state = SelectState::default();
    let screen = rows_of(&draw_menu(&menu, &state, 100, 30));
    let last = at(&screen, "+ add");
    assert_eq!(last, at(&screen, "bravo") + 1, "the add row is the last row of the list: {screen:#?}");
    assert!(!screen.iter().any(|r| r.contains("+ edit")), "a key that needs a row is not a row: {screen:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let buf = draw_menu(&menu, &state, 100, 30);
    assert!(col_of(&buf, last, "\u{2503}").is_some(), "the cursor stands on the add row: {:#?}", rows_of(&buf));
    let reaction = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(reaction.op, None, "Enter opens the editor and sends nothing");
    assert_eq!(menu.editor.as_ref().map(|e| e.key.as_str()), Some("a"), "the editor of the add key is open");
}

#[test]
fn question_menu_takes_y_and_n() {
    let keys = vec![plain_key("y", "yes"), plain_key("n", "no"), plain_key("esc", "cancel")];
    let mut menu = menu_of("confirm", "Delete the key?", vec![item("k1", &["openai"])], keys);
    let mut state = SelectState::default();
    let screen = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(screen.iter().any(|r| r.contains("Delete the key?")), "the question is drawn: {screen:#?}");
    assert!(!screen.iter().any(|r| r.contains('\u{2588}')), "a question has no search row: {screen:#?}");
    let yes = select::on_key(&mut state, &mut menu, ch('y'));
    assert_eq!(yes.op, Some(act("confirm", "k1", "y", None)), "y acts at once");
    let no = select::on_key(&mut state, &mut menu, ch('n'));
    assert_eq!(no.op, Some(act("confirm", "k1", "n", None)), "n acts at once");
    assert!(state.query.is_empty());
}

#[test]
fn esc_clears_then_closes() {
    let rows = vec![
        MenuRow { control: Some(slider(Some(1), "enter", false)), ..item("effort", &["effort", "medium"]) },
        item("engine", &["engine", "x"]),
        item("editor", &["editor", "y"]),
    ];
    let mut menu = menu_of("esc", "Esc", rows, vec![plain_key("enter", "open")]);
    let mut state = SelectState::default();
    type_text(&mut state, &mut menu, "e");
    assert_eq!(state.query, "e");
    let moved = select::on_key(&mut state, &mut menu, named(KeyCode::Right));
    assert_eq!(moved.op, None, "a move sends nothing");
    assert_eq!(state.moved, Some(("effort".to_owned(), 2)), "the slider moved one stop");
    let first = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(first.op.is_none() && !first.close, "the first Esc puts the stop back");
    assert_eq!(state.moved, None);
    assert_eq!(state.query, "e", "and keeps the query");
    let second = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(second.op.is_none() && !second.close, "the second Esc clears the query");
    assert!(state.query.is_empty());
    let third = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert_eq!(third.op, Some(act("esc", "effort", "esc", None)), "the third Esc is sent");
    assert!(third.close, "and the menu closes");
}

fn tab_run(name: &str, args: &str) -> Op {
    Op::SlashCommand { name: name.into(), args: args.into() }
}

#[test]
fn tab_runs_the_next_tab() {
    let events = [tab_event("screen-waves", 0, 6), tab_event("gate", 1, 2), tab_event("screen-git", 2, 4)];
    let mut state = SelectState::default();
    let mut first = state_of(&events[0]);
    first.selected = 3;
    let to_gate = select::on_key(&mut state, &mut first, named(KeyCode::Tab));
    assert_eq!(to_gate.op, Some(tab_run("workflow", "gate")), "Tab runs the next tab");
    assert!(
        state.cursors.iter().any(|(run, row)| run.as_str() == "workflow waves" && row.as_str() == "screen-waves:3"),
        "the row each tab had selected is kept: {:?}",
        state.cursors
    );
    let mut second = state_of(&events[1]);
    let to_git = select::on_key(&mut state, &mut second, named(KeyCode::Tab));
    assert_eq!(to_git.op, Some(tab_run("workflow", "git")));
    let mut third = state_of(&events[2]);
    let wrap = select::on_key(&mut state, &mut third, named(KeyCode::Tab));
    assert_eq!(wrap.op, Some(tab_run("workflow", "waves")), "and wraps");
    let back = select::on_key(&mut state, &mut third, KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(back.op, Some(tab_run("workflow", "gate")), "shift+tab goes back");
    let mut start = state_of(&events[0]);
    let before = select::on_key(&mut state, &mut start, KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(before.op, Some(tab_run("workflow", "git")), "shift+tab wraps at the first tab");
    let heights: Vec<Option<(u16, u16)>> = events
        .iter()
        .map(|event| extent(&draw_menu(&state_of(event), &SelectState::default(), 100, 30)))
        .collect();
    assert!(heights[0].is_some(), "the overlay is drawn");
    assert!(heights.iter().all(|h| *h == heights[0]), "the overlay is as high on every tab: {heights:?}");
    // the state is kept when only the tab changes, and dropped for other tabs
    let mut shell = app();
    shell.on_event(&events[0]);
    shell.select.cursors.push(("workflow waves".to_owned(), "screen-waves:3".to_owned()));
    shell.on_event(&events[1]);
    assert_eq!(shell.select.cursors, [("workflow waves".to_owned(), "screen-waves:3".to_owned())]);
    shell.on_event(&menu_event("other", "Other", vec![item("o", &["x"])], vec![plain_key("enter", "open")]));
    assert_eq!(shell.select, SelectState::default(), "a menu with other tabs starts a new state");
}

fn engine_keys() -> Vec<MenuKey> {
    vec![plain_key("enter", "open"), plain_key("tab", "next"), plain_key("left", "back"), plain_key("d", "check")]
}

#[test]
fn engine_search_still_round_trips() {
    let rows = vec![item("r1", &["alpha"]), item("r2", &["bravo"]), item("r3", &["charlie"])];
    let mut menu = menu_of("engine", "Engine", rows, engine_keys());
    menu.search = Some(String::new());
    let mut state = SelectState::default();
    let a = select::on_key(&mut state, &mut menu, ch('a'));
    assert_eq!(a.op, Some(act("engine", "r1", "search", Some("a"))), "one search action per character");
    let b = select::on_key(&mut state, &mut menu, ch('b'));
    assert_eq!(b.op, Some(act("engine", "r1", "search", Some("ab"))));
    assert!(state.query.is_empty(), "the engine owns the query");
    assert_eq!(menu.search.as_deref(), Some("ab"));
    assert_eq!(menu.pending, ["a", "ab"]);
    let mut stale = state_of(&menu_event("engine", "Engine", vec![item("s1", &["one"])], engine_keys()));
    stale.search = Some("a".into());
    menu.replace_with(stale, false);
    assert_eq!(menu.rows.len(), 3, "the answer to an old query is ignored");
    assert_eq!(menu.search.as_deref(), Some("ab"));
    let mut fresh = state_of(&menu_event("engine", "Engine", vec![item("s1", &["one"])], engine_keys()));
    fresh.search = Some("ab".into());
    menu.replace_with(fresh, false);
    assert_eq!(menu.rows.len(), 1, "the answer to the last query is taken");
    assert!(menu.pending.is_empty());
    // Tab and Left reach the engine only when the menu lists them
    let listed = select::on_key(&mut state, &mut menu, named(KeyCode::Tab));
    assert_eq!(listed.op, Some(act("engine", "s1", "tab", None)), "a listed Tab is sent");
    let left = select::on_key(&mut state, &mut menu, named(KeyCode::Left));
    assert_eq!(left.op, Some(act("engine", "s1", "left", None)), "a listed Left is sent");
    let right = select::on_key(&mut state, &mut menu, named(KeyCode::Right));
    assert_eq!(right.op, None, "an unlisted Right is not sent");
    // a chord reaches the key of the menu
    let chord = select::on_key(&mut state, &mut menu, ctrl('d'));
    assert_eq!(chord.op, Some(act("engine", "s1", "d", None)), "ctrl+d sends d on a menu with a search");
}

fn effort_rows() -> Vec<MenuRow> {
    vec![
        MenuRow { control: Some(slider(Some(2), "enter", false)), ..item("effort", &["effort", "high"]) },
        MenuRow { control: Some(slider(Some(1), "enter", false)), ..item("thinking", &["thinking", "medium"]) },
    ]
}

#[test]
fn control_shows_on_every_row() {
    let menu = menu_of("controls", "Controls", effort_rows(), vec![plain_key("enter", "save")]);
    let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 100, 30));
    let first = &screen[at(&screen, "effort")];
    assert!(first.contains('\u{2501}') && first.contains('\u{25cf}'), "the selected row has the track: {screen:#?}");
    assert!(first.contains("high"), "and the label of the stop: {screen:#?}");
    let second = &screen[at(&screen, "thinking")];
    assert!(second.contains('\u{2501}') && second.contains('\u{25cf}'), "the other row has its track too: {screen:#?}");
    assert!(second.contains("medium"), "and the label of its stop: {screen:#?}");
}

#[test]
fn control_key_saves_with_its_own_key() {
    let rows = vec![
        MenuRow { control: Some(toggle(true, "space")), ..item("skill-a", &["skill-a", "on"]) },
        MenuRow { control: Some(toggle(false, "enter")), ..item("skill-b", &["skill-b", "off"]) },
        MenuRow { control: Some(slider(Some(1), "enter", false)), ..item("typed", &["typed", "medium"]) },
        MenuRow {
            prompt: Some(MenuPrompt { label: "value".into(), initial: "{cell:1}".into(), ..MenuPrompt::default() }),
            ..item("command", &["command", "cargo test"])
        },
    ];
    let mut menu = menu_of("skills", "Skills", rows, vec![plain_key("enter", "toggle")]);
    let mut state = SelectState::default();
    let enter = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(enter.op, Some(act("skills", "skill-a", "space", Some("false"))), "the toggle sends the key of its control");
    let space = select::on_key(&mut state, &mut menu, ch(' '));
    assert_eq!(space.op, Some(act("skills", "skill-a", "space", Some("false"))), "Space saves too");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let other = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(other.op, Some(act("skills", "skill-b", "enter", Some("true"))), "the other value is sent");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let typed = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(typed.op, None, "Enter on a slider sends nothing");
    assert!(menu.editor.is_none(), "and opens no editor");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let command = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(command.op, None, "Enter on a row without stops opens the editor and sends nothing");
    assert!(menu.editor.is_some(), "the prompt of the row is open");
}

#[test]
fn unsaved_stop_is_dropped_on_leave() {
    let rows = vec![
        MenuRow { control: Some(slider(Some(0), "enter", false)), ..item("effort", &["effort", "low"]) },
        item("thinking", &["thinking", "x"]),
    ];
    let mut menu = menu_of("leave", "Leave", rows, vec![plain_key("enter", "save")]);
    let mut state = SelectState::default();
    let moved = select::on_key(&mut state, &mut menu, named(KeyCode::Right));
    assert_eq!(moved.op, None, "a move sends nothing");
    assert!(state.moved.is_some(), "the stop moved");
    let moving = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(moving[at(&moving, "effort")].contains("medium"), "the moved stop is shown: {moving:#?}");
    let down = select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    assert_eq!(down.op, None, "leaving sends nothing");
    assert_eq!(state.moved, None, "the move is dropped");
    select::on_key(&mut state, &mut menu, named(KeyCode::Up));
    let back = rows_of(&draw_menu(&menu, &state, 100, 30));
    let line = &back[at(&back, "effort")];
    assert!(line.contains("low") && !line.contains("medium"), "the row shows the saved value: {back:#?}");
}

fn frame_rows(app: &App, w: u16, h: u16) -> Vec<String> {
    let parts = FrameParts {
        tail: Vec::new(),
        following: true,
        scrolled: false,
        below: 0,
        home: false,
        activity: ActivityState::default(),
        footer: FooterState::Keys,
    };
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| frame::draw(f, app, &parts, Instant::now())).unwrap();
    screen_rows(terminal.backend())
}

#[test]
fn save_answer_is_shown_in_the_overlay() {
    let mut shell = app();
    shell.full = true;
    let rows = vec![helped("r1", &["alpha", "one"], "Pick the alpha model"), item("r2", &["bravo", "two"])];
    shell.on_event(&menu_event("models", "Models", rows, vec![plain_key("enter", "choose")]));
    let before = frame_rows(&shell, 100, 30);
    let help = at(&before, "Pick the alpha model");
    let lines = shell.on_event(&text_event(TextKind::Finding, "saved effort = high", true));
    assert!(lines.is_empty(), "the answer is not printed in the transcript");
    let after = frame_rows(&shell, 100, 30);
    assert!(after[help].contains("saved effort = high"), "the answer is in the help row: {after:#?}");
    assert!(!after.iter().any(|r| r.contains("Pick the alpha model")), "and takes its place: {after:#?}");
}

#[test]
fn secret_editor_is_masked() {
    let prompt = MenuPrompt { label: "API key".into(), secret: true, ..MenuPrompt::default() };
    let keys = vec![
        plain_key("enter", "open"),
        MenuKey { key: "k".into(), label: "paste another key".into(), prompt: Some(prompt) },
    ];
    let rows = vec![helped("r1", &["alpha", "one"], "Pick the alpha model")];
    let mut menu = menu_of("keys", "Keys", rows, keys);
    let mut state = SelectState::default();
    let opened = select::on_key(&mut state, &mut menu, ctrl('k'));
    assert_eq!(opened.op, None, "the key opens its editor");
    assert!(menu.editor.is_some(), "the editor is open");
    type_text(&mut state, &mut menu, "sk-live-123");
    assert!(state.query.is_empty(), "the keys go to the editor");
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    assert!(!screen.iter().any(|r| r.contains("sk-live") || r.contains("123")), "the key never appears: {screen:#?}");
    let label = at(&screen, "API key");
    assert!(screen[label + 1].contains(&"*".repeat(11)), "a secret shows `*`: {screen:#?}");
    let x = col_of(&buf, label, "API key").expect("the label is drawn");
    assert_eq!(Some(cell(&buf, x, label).fg), dim(), "the label is dim");
    let done = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(done.op, Some(act("keys", "r1", "k", Some("sk-live-123"))), "Enter sends the text");
    assert!(menu.editor.is_none());
}

#[test]
fn key_row_fits_the_row() {
    let rows = vec![
        MenuRow { control: Some(slider(Some(1), "enter", false)), ..item("effort", &["effort", "medium"]) },
        item("plain", &["plain", "x"]),
    ];
    let mut menu = menu_of("keyrow", "Key row", rows, vec![plain_key("enter", "choose"), plain_key("d", "check"), plain_key("esc", "close")]);
    let mut state = SelectState::default();
    let last = |rows: &[String]| rows.iter().rposition(|r| !r.is_empty()).expect("a key row");
    let on_control = rows_of(&draw_menu(&menu, &state, 100, 30));
    let control_keys = on_control[last(&on_control)].clone();
    assert!(!control_keys.contains("esc"), "esc is not in the key row of a row that was not moved: {on_control:#?}");
    assert!(control_keys.contains("change \u{2190}/\u{2192}"), "the word, then the key: {on_control:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Right));
    let moved = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(moved[last(&moved)].contains("undo esc"), "undo esc while a slider is moved: {moved:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let plain = rows_of(&draw_menu(&menu, &state, 100, 30));
    let plain_keys = plain[last(&plain)].clone();
    assert!(plain_keys.contains("choose") && plain_keys.contains("check"), "the keys of the row: {plain:#?}");
    for arrow in ["\u{2190}", "\u{2192}", "\u{2039}", "\u{203a}", "left", "right"] {
        assert!(!plain_keys.contains(arrow), "a row without a control lists no arrow keys ({arrow:?}): {plain:#?}");
    }
    assert_ne!(control_keys, plain_keys, "the key row follows the selected row");
    // entries drop from the end to fit
    let keys = ["open the selected item", "add something", "edit that one", "rename it", "save everything", "paths and globs", "type filter", "kill process"];
    let mut listed = vec![plain_key("enter", keys[0])];
    for (letter, label) in ["a", "e", "r", "s", "p", "t", "k"].iter().zip(&keys[1..]) {
        listed.push(plain_key(letter, label));
    }
    let narrow = menu_of("narrow", "Narrow", vec![item("r1", &["alpha", "one"])], listed);
    let screen = rows_of(&draw_menu(&narrow, &SelectState::default(), 60, 30));
    let row = &screen[last(&screen)];
    assert!(row.contains("open the selected item"), "the first entry stays: {screen:#?}");
    assert!(row.trim().chars().count() <= 48, "the key row fits the 48 columns of text: {row:?}");
    assert!(!screen.iter().any(|r| r.contains("kill process")), "the last entry is dropped: {screen:#?}");
}

fn commands_for_palette() -> Vec<CommandInfo> {
    vec![
        CommandInfo::new("model", "Choose the models"),
        CommandInfo::new("new", "Start a fresh session"),
        CommandInfo::new("help", "Keys, commands and a health check"),
        CommandInfo { kind: CommandKind::Skill, ..CommandInfo::new("abcskill", "A skill") },
        CommandInfo { kind: CommandKind::Setting, ..CommandInfo::new("xyzsetting", "A setting") },
    ]
}

#[test]
fn palette_lists_commands_and_screen_actions() {
    let commands = commands_for_palette();
    let mut palette_state = PaletteState::new(&commands);
    let actions: Vec<Action> = palette_state.rows.iter().map(|item| item.action.clone()).collect();
    for want in [Action::Find, Action::CopyMode, Action::Terminal, Action::Activity] {
        assert!(actions.contains(&want), "the palette lists {want:?}: {actions:?}");
    }
    let first_command = actions.iter().position(|a| matches!(a, Action::Slash(_))).expect("a command row");
    let last_action = actions.iter().rposition(|a| !matches!(a, Action::Slash(_))).expect("an action row");
    assert!(last_action < first_command, "the actions of the screen come first, then the commands: {actions:?}");
    for c in "ab".chars() {
        palette_state.on_key(ch(c));
    }
    let skill = |p: &PaletteState| p.shown.iter().any(|i| p.rows[*i].action == Action::Slash("abcskill".into()));
    assert!(!skill(&palette_state), "two characters do not show a skill");
    palette_state.on_key(ch('c'));
    assert!(skill(&palette_state), "three characters show it");
    // the palette and a notice stand on the same surface as the menus
    let mut stack = DialogStack::default();
    stack.push(cmdpalette::open(&commands));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| dialog::draw(f, Rect::new(0, 0, 100, 30), &stack)).unwrap();
    let palette_rows = rows_of(terminal.backend().buffer());
    assert!(palette_rows[first_text_row(&palette_rows)].contains("esc"), "esc stands in the title row: {palette_rows:#?}");
    assert!(extent(terminal.backend().buffer()).is_some(), "the palette is painted on the panel: {palette_rows:#?}");
    let mut notices = DialogStack::default();
    notices.push(Dialog::Notice { title: "Heads up".into(), rows: vec!["First line".into(), "Second line".into()] });
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| dialog::draw(f, Rect::new(0, 0, 100, 30), &notices)).unwrap();
    let notice_rows = rows_of(terminal.backend().buffer());
    assert!(notice_rows[first_text_row(&notice_rows)].contains("Heads up"), "the title: {notice_rows:#?}");
    assert!(notice_rows[first_text_row(&notice_rows)].contains("esc"), "esc stands in the title row: {notice_rows:#?}");
    assert!(notice_rows.iter().any(|r| r.contains("First line")), "{notice_rows:#?}");
    assert!(extent(terminal.backend().buffer()).is_some(), "the notice is painted on the panel: {notice_rows:#?}");
}

fn span(text: &str, tone: StatsTone) -> StatsSpan {
    StatsSpan { text: text.into(), tone }
}

fn stats_line(key: &str, label: &str, value: Vec<StatsSpan>) -> StatsViewLine {
    StatsViewLine { key: key.into(), section: false, label: label.into(), value }
}

fn section(label: &str) -> StatsViewLine {
    StatsViewLine { key: label.into(), section: true, label: label.into(), value: Vec::new() }
}

#[test]
fn stats_use_the_surface() {
    let view = StatsView {
        menu: "stats".into(),
        title: "this session".into(),
        bar: Vec::new(),
        keys: vec![plain_key("x", "export")],
        lines: vec![
            section("spend"),
            stats_line("spend.total", "total", vec![span("$0.42", StatsTone::Plain)]),
            section("cache"),
            stats_line(
                "cache.saved",
                "saved",
                vec![span("$1.20", StatsTone::Ok), span(" after write costs", StatsTone::Dim)],
            ),
            stats_line("calls.failed", "failed", vec![span("3 (2.9%)", StatsTone::Warn)]),
        ],
        footer: "enter on a line for its calls".into(),
        selected: None,
        tabs: ["Session", "Project", "Everything"]
            .iter()
            .map(|label| MenuTab { label: (*label).to_owned(), run: format!("context {}", label.to_lowercase()) })
            .collect(),
        tab: 0,
        period: Some(Control {
            kind: ControlKind::Slider,
            stops: stops(&[("today", "today"), ("7d", "7 days"), ("30d", "30 days")]),
            current: Some(1),
            recommended: None,
            typed: false,
            key: "period".into(),
        }),
    };
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| select::draw_stats(f, Rect::new(0, 0, 100, 30), &view)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let screen = rows_of(&buf);
    let title = at(&screen, "this session");
    assert!(screen[title].contains("esc"), "esc stands in the title row: {screen:#?}");
    let tabs = at(&screen, "Session");
    assert!(screen[tabs].contains("Session   Project   Everything"), "the tabs stand 3 apart: {screen:#?}");
    let session = col_of(&buf, tabs, "Session").expect("the open tab is drawn");
    assert!(cell(&buf, session, tabs).modifier.contains(Modifier::BOLD), "the open tab is bold");
    assert_eq!(Some(cell(&buf, session, tabs).fg), palette::style(Style::Path).fg, "and cyan");
    let project = col_of(&buf, tabs, "Project").expect("the other tabs are drawn");
    assert_eq!(Some(cell(&buf, project, tabs).fg), dim(), "the others are dim");
    assert!(screen.iter().any(|r| r.trim() == "spend"), "a section title: {screen:#?}");
    let saved = at(&screen, "$1.20");
    let ok = col_of(&buf, saved, "$1.20").expect("the value is drawn");
    assert_eq!(Some(cell(&buf, ok, saved).fg), palette::style(Style::Ok).fg, "an Ok span is Ok");
    let note = col_of(&buf, saved, "after write costs").expect("the dim span is drawn");
    assert_eq!(Some(cell(&buf, note, saved).fg), dim(), "a Dim span is dim");
    let failed = at(&screen, "3 (2.9%)");
    let warn = col_of(&buf, failed, "3 (2.9%)").expect("the value is drawn");
    assert_eq!(Some(cell(&buf, warn, failed).fg), palette::style(Style::Warn).fg, "a Warn span is Warn");
    let period = at(&screen, "7 days");
    let help = at(&screen, "enter on a line for its calls");
    assert!(screen[period].contains('\u{2501}'), "the period is a slider: {screen:#?}");
    assert!(period < help && help - period <= 2, "the period is in the row above the help row: {screen:#?}");
    let keys = at(&screen, "export");
    assert!(keys > help, "the keys are in the key row, last: {screen:#?}");
}

/// Eight long rows in two groups; the wide one has tabs and a control, the other neither.
fn long_menu(wide: bool) -> MenuState {
    let mut rows = Vec::new();
    for i in 0..8 {
        let name = format!("a-very-long-name-that-keeps-going-on-and-on-{i}");
        let value = "a very long value that cannot possibly fit in any of the narrow overlays we draw";
        let mut row = grouped(&format!("r{i}"), &name, if i < 4 { "First group" } else { "Second group" });
        row.cells.push(value.into());
        row.hint = Some("a hint that is longer than eighteen columns".into());
        if i == 2 && wide {
            row.control = Some(slider(Some(1), "enter", false));
        }
        rows.push(MenuRow { help: Some("a help text that is far too long for the overlay and must be cut to the row ".repeat(3)), ..row });
    }
    let keys = vec![plain_key("enter", "choose the row"), plain_key("d", "check them all"), plain_key("e", "edit the value"), plain_key("r", "rename it")];
    let mut menu = menu_of("long", "Menu title", rows, keys);
    if wide {
        menu.tabs = tab_list();
    }
    menu
}

#[test]
fn fits_at_four_widths() {
    for tabs in [true, false] {
        let menu = long_menu(tabs);
        let longest = menu.rows.iter().map(|r| r.cells.iter().map(|c| c.chars().count()).sum::<usize>()).max().unwrap_or(0);
        for width in [60u16, 80, 120, 200] {
            let buf = draw_menu(&menu, &SelectState::default(), width, 30);
            let screen = rows_of(&buf);
            let size = Size::of(width, 30);
            let w = if tabs { size.panel_w(Panel::Settings) } else { size.panel_grown(Panel::Small, longest) };
            let left = (width - w) / 2;
            let title = at(&screen, "Menu title");
            assert!(screen[title].contains("esc"), "{width}: esc in the title row: {screen:#?}");
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    let symbol = buf[(x, y)].symbol();
                    if symbol.trim().is_empty() {
                        continue;
                    }
                    assert!(
                        x >= left && x < left + w,
                        "{width} columns, tabs {tabs}: {symbol:?} at ({x}, {y}) is outside the overlay of {w} columns: {screen:#?}"
                    );
                    assert!(x < left + w - 4, "{width} columns, tabs {tabs}: {symbol:?} at ({x}, {y}) is in the right inset: {screen:#?}");
                }
            }
            let (top, bottom) = extent(&buf).expect("the overlay is painted");
            assert!(bottom - top < 29, "{width}: the overlay leaves a row above and below: {top}..{bottom}");
        }
    }
}
