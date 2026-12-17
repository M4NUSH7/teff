//! Frozen tests of the full-screen menus: the panel, the rows, the controls, the reading box, the reader, the key row and the answers.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use teff_core::protocol::{
    Control, ControlKind, ControlStop, Event, MenuKey, MenuPrompt, MenuRow, MenuSearch, MenuTab, Op, RowMark,
    StatsSpan, StatsTone, StatsView, StatsViewLine,
};

use super::{plain_key, row as menu_row};
use crate::tui::marks::{self, Mark};
use crate::tui::menu::MenuState;
use crate::tui::palette;
use crate::tui::parts;
use crate::tui::select::{self, SelectState};
use crate::tui::space::{self, Panel, Size};
use crate::tui::theme::Token;

const SIZES: [(u16, u16); 4] = [(60, 15), (80, 24), (120, 36), (188, 50)];
const BAR: &str = "\u{2503}";
const CUT: char = '\u{2026}';

// ---- keys ----

fn named(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn type_text(state: &mut SelectState, menu: &mut MenuState, text: &str) {
    for c in text.chars() {
        select::on_key(state, menu, named(KeyCode::Char(c)));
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

fn menu_of(id: &str, title: &str, rows: Vec<MenuRow>, keys: Vec<MenuKey>) -> MenuState {
    MenuState::from_event(&menu_event(id, title, rows, keys)).expect("an Event::Menu gives a menu")
}

fn item(key: &str, cells: &[&str]) -> MenuRow {
    menu_row(key, cells)
}

fn helped(key: &str, cells: &[&str], help: &str) -> MenuRow {
    MenuRow { help: Some(help.into()), ..item(key, cells) }
}

fn models_menu() -> MenuState {
    let rows = vec![
        helped("r1", &["alpha", "one"], "Pick the alpha model"),
        helped("r2", &["bravo", "two"], "Pick the bravo model"),
        helped("r3", &["charlie", "three"], "Pick the charlie model"),
        helped("r4", &["delta", "four"], "Pick the delta model"),
    ];
    menu_of("models", "Models", rows, vec![plain_key("enter", "choose"), plain_key("d", "check"), plain_key("esc", "close")])
}

fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("row {i:02}")).collect()
}

fn list_menu(id: &str, names: &[String]) -> MenuState {
    let rows: Vec<MenuRow> = names.iter().enumerate().map(|(i, name)| item(&format!("r{i}"), &[name.as_str()])).collect();
    menu_of(id, "List", rows, vec![plain_key("enter", "choose")])
}

fn stops(list: &[(&str, &str)]) -> Vec<ControlStop> {
    list.iter().map(|(value, label)| ControlStop { value: (*value).to_owned(), label: (*label).to_owned() }).collect()
}

fn slider(current: Option<usize>) -> Control {
    Control {
        kind: ControlKind::Slider,
        stops: stops(&[("low", "low"), ("medium", "medium"), ("high", "high")]),
        current,
        recommended: Some(1),
        typed: false,
        key: "enter".into(),
    }
}

fn toggle(on: bool) -> Control {
    Control {
        kind: ControlKind::Toggle,
        stops: stops(&[("true", "on"), ("false", "off")]),
        current: Some(usize::from(!on)),
        recommended: None,
        typed: false,
        key: "enter".into(),
    }
}

fn tab_list(labels: &[&str]) -> Vec<MenuTab> {
    labels.iter().map(|label| MenuTab { label: (*label).to_owned(), run: format!("settings {label}") }).collect()
}

fn control_menu() -> MenuState {
    let rows = vec![
        MenuRow { control: Some(toggle(true)), ..item("cache", &["Prompt cache", "on"]) },
        MenuRow { control: Some(toggle(false)), ..item("warm", &["Keep the cache warm", "off"]) },
        MenuRow { control: Some(slider(Some(1))), ..item("effort", &["Effort", "medium"]) },
        MenuRow { control: Some(slider(Some(2))), ..item("review", &["Ask the reviewer when unsure", "high"]) },
    ];
    menu_of("settings", "Settings", rows, vec![plain_key("enter", "change")])
}

fn command_of(len: usize) -> String {
    let phrase = "cargo test --workspace --no-fail-fast --features integration,slow -- --test-threads=4 ";
    let mut text: String = phrase.chars().cycle().take(len - 1).collect();
    text.push('x');
    text
}

fn command_menu(cmd: &str) -> MenuState {
    let prompt = MenuPrompt { label: "Test command".into(), initial: "{cell:1}".into(), ..MenuPrompt::default() };
    let rows = vec![
        MenuRow { prompt: Some(prompt), ..item("cmd", &["Test command", cmd]) },
        item("tiger", &["tiger", "x"]),
    ];
    menu_of("steps", "Steps", rows, vec![plain_key("esc", "close")])
}

fn words(count: usize) -> String {
    (1..=count).map(|i| format!("w{i:03}")).collect::<Vec<_>>().join(" ")
}

// ---- drawing ----

fn draw_menu(menu: &MenuState, state: &SelectState, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, state)).unwrap();
    terminal.backend().buffer().clone()
}

fn draw_stats(view: &StatsView, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw_stats(f, Rect::new(0, 0, w, h), view)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_string(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| row_string(buf, y)).collect()
}

/// The first row that holds `needle`.
fn at(rows: &[String], needle: &str) -> u16 {
    let found = rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("no row holds {needle:?}: {rows:#?}"));
    u16::try_from(found).expect("a row index fits")
}

fn text_from(buf: &Buffer, x0: u16, y: u16) -> String {
    (x0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn text_at(buf: &Buffer, y: u16, x0: u16, len: usize) -> String {
    (x0..buf.area.width).take(len).map(|x| buf[(x, y)].symbol()).collect()
}

/// The column where `needle` starts in row `y`.
fn col_of(buf: &Buffer, y: u16, needle: &str) -> Option<u16> {
    (0..buf.area.width).find(|&x0| text_from(buf, x0, y).starts_with(needle))
}

fn is_fg(buf: &Buffer, x: u16, y: u16, token: Token) -> bool {
    Some(buf[(x, y)].fg) == parts::style(token).fg
}

fn flat(buf: &Buffer) -> String {
    rows_of(buf).concat().replace(BAR, "").split_whitespace().collect()
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

fn last_text_row(rows: &[String]) -> usize {
    rows.iter().rposition(|r| !r.is_empty()).expect("a key row")
}

/// The panel: every cell on the panel ground, the tint or the raised ground.
struct Bounds {
    x0: u16,
    x1: u16,
    y0: u16,
    y1: u16,
}

impl Bounds {
    fn width(&self) -> u16 {
        self.x1 - self.x0 + 1
    }

    fn height(&self) -> u16 {
        self.y1 - self.y0 + 1
    }
}

fn bounds(buf: &Buffer) -> Bounds {
    let on = |x: u16, y: u16| {
        let bg = Some(buf[(x, y)].bg);
        [Token::Panel, Token::Select, Token::Raised].iter().any(|t| bg == palette::surface(*t))
    };
    let mut found: Option<Bounds> = None;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if !on(x, y) {
                continue;
            }
            found = Some(match found {
                Some(b) => Bounds { x0: b.x0.min(x), x1: b.x1.max(x), y0: b.y0.min(y), y1: b.y1.max(y) },
                None => Bounds { x0: x, x1: x, y0: y, y1: y },
            });
        }
    }
    found.expect("a panel is drawn")
}

/// The column the values start in, for a panel whose longest label with a value is `longest` columns.
fn value_x(b: &Bounds, longest: usize) -> u16 {
    let tw = usize::from(b.width() - 2 * space::IN);
    let value_w = u16::try_from(space::value_w(tw, longest)).expect("a value column fits");
    b.x0 + b.width() - space::IN - value_w
}

fn raised_rows(buf: &Buffer, b: &Bounds) -> Vec<u16> {
    let raised = palette::surface(Token::Raised).expect("the raised ground has a colour at this depth");
    (b.y0..=b.y1).filter(|&y| buf[(b.x0, y)].bg == raised && buf[(b.x1, y)].bg == raised).collect()
}

fn width_of(text: &str) -> u16 {
    u16::try_from(text.chars().count()).expect("a text fits")
}

// ---- tests ----

#[test]
fn panel_size_and_place() {
    let short = models_menu();
    let tall = list_menu("tall", &numbered(60));
    let grown = list_menu("grown", &["n".repeat(100), "short".to_owned(), "other".to_owned()]);
    for (cols, rows) in SIZES {
        let size = Size::of(cols, rows);
        let cases = [
            ("short", &short, size.panel_w(Panel::Small)),
            ("tall", &tall, size.panel_w(Panel::Small)),
            ("grown", &grown, size.panel_grown(Panel::Small, 100)),
        ];
        for (what, menu, width) in cases {
            let buf = draw_menu(menu, &SelectState::default(), cols, rows);
            let b = bounds(&buf);
            let shown = format!("{what} at {cols}x{rows}: {:#?}", rows_of(&buf));
            assert_eq!(b.width(), width, "the width of its kind, grown to its longest row: {shown}");
            assert_eq!(b.x0, (cols - width) / 2, "centred on the whole screen: {shown}");
            assert_eq!(b.y0, size.panel_y(b.height()), "centred in height, a tiny screen from row 1: {shown}");
            assert!(b.height() <= size.panel_h(u16::MAX), "never taller than the rows less 2: {shown}");
            if what == "tall" {
                assert_eq!(b.height(), size.panel_h(u16::MAX), "a long list takes the rows it may: {shown}");
            } else if !size.tiny() {
                assert!(b.height() < size.panel_h(u16::MAX), "a short list is not as tall as the screen: {shown}");
            }
        }
    }
}

#[test]
fn tint_covers_the_panel() {
    let menu = models_menu();
    let tint = palette::surface(Token::Select).expect("the selection has a colour at this depth");
    let ground = palette::surface(Token::Panel).expect("the panel has a colour at this depth");
    for (cols, rows) in [(60u16, 15u16), (80, 24), (100, 30)] {
        let buf = draw_menu(&menu, &SelectState::default(), cols, rows);
        let screen = rows_of(&buf);
        let b = bounds(&buf);
        let chosen = at(&screen, "alpha");
        for x in b.x0..=b.x1 {
            assert_eq!(buf[(x, chosen)].bg, tint, "column {x} of the chosen row at {cols}x{rows} has the tint: {screen:#?}");
        }
        assert_eq!(buf[(b.x0 + space::ROW_BAR, chosen)].symbol(), BAR, "the bar stands in the first column: {screen:#?}");
        assert!(is_fg(&buf, b.x0 + space::ROW_BAR, chosen, Token::Path), "the bar is cyan");
        if b.x1 + 1 < cols {
            assert_ne!(buf[(b.x1 + 1, chosen)].bg, tint, "the tint ends with the panel");
        }
        let other = at(&screen, "bravo");
        for x in b.x0..=b.x1 {
            assert_eq!(buf[(x, other)].bg, ground, "column {x} of another row stays on the panel: {screen:#?}");
        }
        assert_eq!(buf[(b.x0 + space::ROW_BAR, other)].symbol(), " ", "only the chosen row has a bar");
    }
}

fn marked_menus() -> Vec<MenuState> {
    let marked = vec![
        MenuRow { mark: RowMark::On, ..item("m1", &["alpha-on", "one"]) },
        MenuRow { mark: RowMark::Warn, ..item("m2", &["bravo-warn", "two"]) },
        MenuRow { mark: RowMark::Fail, ..item("m3", &["charlie-fail", "three"]) },
        MenuRow { changed: true, ..item("m4", &["delta-changed", "four"]) },
        item("m5", &["echo-plain", "five"]),
    ];
    let grouped = vec![
        MenuRow { group: Some("Connected".into()), mark: RowMark::On, ..item("g1", &["anthropic", "key ends 4f2a"]) },
        MenuRow { group: Some("Connected".into()), mark: RowMark::Warn, ..item("g2", &["openai", "slow"]) },
        MenuRow { group: Some("Available".into()), ..item("g3", &["groq", "needs a key"]) },
        MenuRow { group: Some("Available".into()), changed: true, ..item("g4", &["mistral", "needs a key"]) },
    ];
    let controls = vec![
        MenuRow { mark: RowMark::On, control: Some(toggle(true)), ..item("t1", &["Prompt cache", "on"]) },
        MenuRow { changed: true, control: Some(slider(Some(2))), ..item("t2", &["Effort", "high"]) },
        MenuRow { control: Some(toggle(false)), ..item("t3", &["Keep the cache warm", "off"]) },
    ];
    let keys = || vec![plain_key("enter", "open")];
    let mut settings = menu_of("settings", "Settings", controls, keys());
    settings.tabs = tab_list(&["Essentials", "Models"]);
    vec![menu_of("marked", "Marked", marked, keys()), menu_of("grouped", "Providers", grouped, keys()), settings]
}

fn mark_of(row: &MenuRow) -> Option<Mark> {
    if row.changed {
        return Some(Mark::Changed);
    }
    // a toggle says on or off itself: no tick beside it
    let toggled = row.control.as_ref().is_some_and(|c| c.kind == ControlKind::Toggle);
    match row.mark {
        RowMark::On if !toggled => Some(Mark::Chosen),
        RowMark::Warn => Some(Mark::Refused),
        RowMark::Fail => Some(Mark::Failed),
        _ => None,
    }
}

#[test]
fn mark_never_touches_a_word() {
    for menu in marked_menus() {
        for (cols, rows) in [(60u16, 24u16), (80, 24), (100, 30), (120, 36)] {
            let buf = draw_menu(&menu, &SelectState::default(), cols, rows);
            let screen = rows_of(&buf);
            let b = bounds(&buf);
            let mark_x = b.x0 + space::ROW_MARK;
            for row in &menu.rows {
                let label = row.cells[0].as_str();
                let y = at(&screen, label);
                let shown = format!("{label} in {} at {cols}x{rows}: {screen:#?}", menu.id);
                assert_eq!(col_of(&buf, y, label), Some(b.x0 + space::ROW_TEXT), "the word starts in the text column: {shown}");
                assert_eq!(buf[(mark_x + 1, y)].symbol(), " ", "a blank column follows the mark column: {shown}");
                match mark_of(row) {
                    Some(m) => {
                        let (glyph, token) = marks::mark(m, false);
                        assert_eq!(buf[(mark_x, y)].symbol(), glyph, "the mark of the table stands in the mark column: {shown}");
                        assert!(is_fg(&buf, mark_x, y, token), "the mark has the colour of the table: {shown}");
                    }
                    None => assert_eq!(buf[(mark_x, y)].symbol(), " ", "no mark, no glyph: {shown}"),
                }
            }
        }
    }
}

#[test]
fn every_row_shows_its_control() {
    let on = "\u{2501}\u{2501}\u{25cf}";
    let off = "\u{25cf}\u{2501}\u{2501}";
    let middle = "\u{25cb}\u{2501}\u{2501}\u{25cf}\u{2501}\u{2501}\u{25cb}";
    let high = "\u{25cb}\u{2501}\u{2501}\u{25c6}\u{2501}\u{2501}\u{25cf}";
    let rows = [
        ("Prompt cache", "on", on),
        ("Keep the cache warm", "off", off),
        ("Effort", "medium", middle),
        ("Ask the reviewer when unsure", "high", high),
    ];
    for (cols, height) in [(100u16, 30u16), (80, 24)] {
        for chosen in [0usize, 2] {
            let mut menu = control_menu();
            menu.selected = chosen;
            let buf = draw_menu(&menu, &SelectState::default(), cols, height);
            let screen = rows_of(&buf);
            let b = bounds(&buf);
            let v = value_x(&b, 28);
            for (n, (label, word, track)) in rows.iter().enumerate() {
                let y = at(&screen, label);
                let shown = format!("{label}, row {chosen} chosen, at {cols}x{height}: {screen:#?}");
                assert!(!screen[usize::from(y)].contains(CUT), "the label is whole: {shown}");
                assert_eq!(text_at(&buf, y, v, word.len()), *word, "the word stands in the value column: {shown}");
                let len = width_of(track);
                assert_eq!(text_at(&buf, y, v - space::TRACK - len, usize::from(len)), *track, "the track ends 4 columns before the value: {shown}");
                if n != chosen {
                    for x in v - space::TRACK..v {
                        assert_eq!(buf[(x, y)].symbol(), " ", "the gap before the value is blank: {shown}");
                    }
                    assert!(!screen[usize::from(y)].contains('\u{2039}') && !screen[usize::from(y)].contains('\u{203a}'), "arrows only on the chosen slider: {shown}");
                }
            }
            if chosen == 2 {
                let line = &screen[usize::from(at(&screen, "Effort"))];
                assert!(line.contains('\u{2039}') && line.contains('\u{203a}'), "the chosen slider has its arrows: {screen:#?}");
            }
        }
    }
}

#[test]
fn narrow_slider() {
    let rows = vec![
        MenuRow { control: Some(slider(Some(1))), ..item("effort", &["Effort", "medium"]) },
        MenuRow { control: Some(toggle(true)), ..item("cache", &["Prompt cache", "on"]) },
        MenuRow { control: Some(slider(Some(2))), ..item("keep", &["Keep the cache for", "high"]) },
    ];
    let menu = menu_of("settings", "Settings", rows, vec![plain_key("enter", "change")]);
    let buf = draw_menu(&menu, &SelectState::default(), 60, 24);
    let screen = rows_of(&buf);
    let b = bounds(&buf);
    let v = value_x(&b, 18);
    let chosen = at(&screen, "Effort");
    assert_eq!(text_at(&buf, chosen, v, 10), "\u{2039} medium \u{203a}", "a narrow slider is its value between arrows: {screen:#?}");
    let toggle_row = at(&screen, "Prompt cache");
    assert_eq!(text_at(&buf, toggle_row, v, 6), "\u{2501}\u{2501}\u{25cf} on", "a narrow toggle keeps its track before its word: {screen:#?}");
    let other = at(&screen, "Keep the cache for");
    assert_eq!(text_at(&buf, other, v, 4), "high", "another slider is its value: {screen:#?}");
    for label in ["Effort", "Keep the cache for"] {
        let line = &screen[usize::from(at(&screen, label))];
        assert!(!line.contains('\u{2501}') && !line.contains('\u{25cb}'), "no track in a narrow slider: {screen:#?}");
    }
    assert!(!screen[usize::from(other)].contains('\u{2039}'), "arrows only on the chosen slider: {screen:#?}");
    assert!(screen.iter().all(|r| !r.contains(CUT)), "the labels are whole: {screen:#?}");
}

fn custom_menu(help: &str, value: &str) -> MenuState {
    let control = Control {
        kind: ControlKind::Slider,
        stops: stops(&[("0.5", "50%"), ("0.7", "70%"), ("0.85", "85%")]),
        current: None,
        recommended: Some(1),
        typed: false,
        key: "enter".into(),
    };
    let rows = vec![
        MenuRow { control: Some(control), help: Some(help.into()), ..item("compact", &["Compact the context at", value]) },
        item("other", &["Other", "x"]),
    ];
    menu_of("settings", "Settings", rows, vec![plain_key("esc", "close")])
}

#[test]
fn custom_value_is_shown_as_it_is() {
    let own = "your own value, set in ~/.teff/config.toml";
    let mut menu = custom_menu(own, "65%");
    let mut state = SelectState::default();
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    let v = value_x(&bounds(&buf), 22);
    let y = at(&screen, "Compact the context at");
    assert_eq!(text_at(&buf, y, v, 3), "65%", "the value stands at the right: {screen:#?}");
    assert!(!screen[usize::from(y)].contains('\u{25cf}'), "no stop is chosen: {screen:#?}");
    assert!(screen.iter().any(|r| r.contains(own)), "the help line names the file: {screen:#?}");
    assert!(screen.iter().all(|r| !r.contains("recommended")), "the note of a slider does not take the line: {screen:#?}");
    let enter = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(enter.op, None, "enter on a slider saves nothing");
    assert!(menu.editor.is_none(), "enter on a slider opens no editor");
    assert_eq!(state.moved, None);
    let right = select::on_key(&mut state, &mut menu, named(KeyCode::Right));
    assert_eq!(right.op, None, "an arrow saves nothing");
    assert_eq!(state.moved, Some(("compact".to_owned(), 0)), "an arrow picks a shipped stop");
    let save = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(save.op, Some(act("settings", "compact", "enter", Some("0.5"))), "only enter replaces the custom value");
    let accepted = "Anthropic takes 5 min or 1 hour: 1 hour in use";
    let own_life = custom_menu(accepted, "36m");
    let buf = draw_menu(&own_life, &SelectState::default(), 100, 30);
    let screen = rows_of(&buf);
    assert!(screen.iter().any(|r| r.contains(accepted)), "the line of the engine stands in its place: {screen:#?}");
    let y = at(&screen, "Compact the context at");
    assert_eq!(text_at(&buf, y, v, 3), "36m", "the value stands at the right: {screen:#?}");
}

#[test]
fn columns_line_up() {
    let rows = vec![
        item("r1", &["alpha", "one", "x"]),
        item("r2", &["bravo-two", "medium", "yy"]),
        item("r3", &["charlie", "anthropic/model", "zzz"]),
    ];
    let menu = menu_of("columns", "Columns", rows, vec![plain_key("enter", "open")]);
    for (cols, height) in [(100u16, 30u16), (120, 36)] {
        let buf = draw_menu(&menu, &SelectState::default(), cols, height);
        let screen = rows_of(&buf);
        let b = bounds(&buf);
        let first = b.x0 + space::ROW_TEXT;
        let second = first + 9 + space::CELL;
        let last = value_x(&b, 9);
        for row in &menu.rows {
            let y = at(&screen, &row.cells[0]);
            let shown = format!("{} at {cols}x{height}: {screen:#?}", row.cells[0]);
            assert_eq!(col_of(&buf, y, &row.cells[0]), Some(first), "the first cells start in one column: {shown}");
            assert_eq!(text_at(&buf, y, second, row.cells[1].len()), row.cells[1], "the second cells stand 3 after the longest first cell: {shown}");
            assert_eq!(text_at(&buf, y, last, row.cells[2].len()), row.cells[2], "the values start in one column: {shown}");
        }
    }
}

#[test]
fn long_names_stay_different() {
    let hint = "128k  $$";
    let names: Vec<String> = ["abc", "abd", "xyz"].iter().map(|tag| format!("{:-<57}{tag}", "tokenrouter/deepseek/deepseek-v4-long")).collect();
    assert!(names.iter().all(|n| n.chars().count() == 60), "three names of 60 characters");
    let rows: Vec<MenuRow> =
        names.iter().enumerate().map(|(i, n)| MenuRow { hint: Some(hint.into()), ..item(&format!("m{i}"), &[n.as_str()]) }).collect();
    let menu = menu_of("models", "Models", rows, vec![plain_key("enter", "choose")]);
    let size = Size::of(80, 24);
    let buf = draw_menu(&menu, &SelectState::default(), 80, 24);
    let screen = rows_of(&buf);
    let b = bounds(&buf);
    let longest = 60 + usize::from(space::CELL) + hint.len();
    assert_eq!(b.width(), size.panel_grown(Panel::Small, longest), "the panel grows to the longest row: {screen:#?}");
    let room = usize::from(b.width() - 2 * space::IN) - hint.len() - usize::from(space::CELL);
    let mut shown: Vec<String> = Vec::new();
    for name in &names {
        let cut = parts::cut_middle(name, room);
        assert!(cut.shortened && cut.text.contains(CUT), "the name does not fit");
        let y = at(&screen, &cut.text);
        assert!(screen[usize::from(y)].ends_with(hint), "the hint stands flush right: {screen:#?}");
        shown.push(screen[usize::from(y)].clone());
    }
    assert!(shown[0] != shown[1] && shown[1] != shown[2] && shown[0] != shown[2], "three long names stay three different rows: {shown:#?}");
}

fn reading_menu(name: &str) -> MenuState {
    let rows = vec![
        MenuRow { hint: Some("256k  $$".into()), ..item("long", &[name]) },
        MenuRow { hint: Some("8k  $".into()), ..item("short", &["short-name"]) },
    ];
    menu_of("models", "Models", rows, vec![plain_key("enter", "choose")])
}

#[test]
fn reading_box_shows_the_rest() {
    let long = format!("{}end", "model/".repeat(15));
    let huge = format!("{}end", "model/".repeat(38));
    let size = Size::of(80, 24);
    let buf = draw_menu(&reading_menu(&long), &SelectState::default(), 80, 24);
    let screen = rows_of(&buf);
    let b = bounds(&buf);
    let boxed = raised_rows(&buf, &b);
    assert!(!boxed.is_empty() && boxed.len() <= usize::from(size.read_box()), "up to 3 rows on the raised ground: {screen:#?}");
    assert!(boxed.iter().all(|&y| y > at(&screen, "short-name")), "under the list: {screen:#?}");
    let text: String = boxed.iter().map(|&y| squeezed(&screen[usize::from(y)])).collect();
    assert!(text.contains(&long), "the full name is on the screen: {screen:#?}");
    let last = &screen[usize::from(*boxed.last().expect("a row"))];
    assert!(!last.ends_with("ctrl+o read all"), "nothing is left to read: {screen:#?}");
    let buf = draw_menu(&reading_menu(&huge), &SelectState::default(), 80, 24);
    let screen = rows_of(&buf);
    let boxed = raised_rows(&buf, &bounds(&buf));
    assert_eq!(boxed.len(), usize::from(size.read_box()), "all the rows of the box: {screen:#?}");
    assert!(screen[usize::from(*boxed.last().expect("a row"))].ends_with("ctrl+o read all"), "what does not fit ends in `ctrl+o read all`: {screen:#?}");
    let tiny = Size::of(60, 15);
    let buf = draw_menu(&reading_menu(&huge), &SelectState::default(), 60, 15);
    let screen = rows_of(&buf);
    let boxed = raised_rows(&buf, &bounds(&buf));
    assert_eq!(boxed.len(), usize::from(tiny.read_box()), "one row under 20 rows: {screen:#?}");
    assert!(screen[usize::from(boxed[0])].ends_with("ctrl+o read all"), "{screen:#?}");
}

#[test]
fn reader_opens_and_goes_back() {
    let text = words(400);
    let rows = vec![item("alpha", &["alpha", "x"]), item("notes", &["Notes", text.as_str()])];
    let mut menu = menu_of("notes", "Reading", rows, vec![plain_key("esc", "close")]);
    menu.selected = 1;
    let mut state = SelectState::default();
    let opened = select::on_key(&mut state, &mut menu, ctrl('o'));
    assert!(opened.op.is_none() && !opened.close, "ctrl+o sends nothing");
    let screen = rows_of(&draw_menu(&menu, &state, 80, 24));
    assert!(screen.iter().all(|r| !r.contains("alpha")), "the reader takes the place of the list: {screen:#?}");
    assert!(screen.iter().any(|r| r.contains("w001")), "the text starts at the top: {screen:#?}");
    assert!(screen.iter().all(|r| !r.contains("w400")), "the end is not in view yet: {screen:#?}");
    for _ in 0..60 {
        select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    }
    let screen = rows_of(&draw_menu(&menu, &state, 80, 24));
    assert!(screen.iter().any(|r| r.contains("w400")), "the arrows scroll to the end: {screen:#?}");
    assert!(screen.iter().all(|r| !r.contains("w001")), "{screen:#?}");
    let back = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(back.op.is_none() && !back.close, "esc goes back and sends nothing");
    let buf = draw_menu(&menu, &state, 80, 24);
    let screen = rows_of(&buf);
    assert!(screen.iter().any(|r| r.contains("alpha")), "the list is back: {screen:#?}");
    assert_eq!(menu.selected, 1, "the same row stands chosen");
    let chosen = at(&screen, "Notes");
    assert_eq!(buf[(bounds(&buf).x0 + space::ROW_BAR, chosen)].symbol(), BAR, "the row of the text has the bar: {screen:#?}");
}

#[test]
fn edit_gets_the_whole_value() {
    let cmd = command_of(130);
    assert_eq!(cmd.chars().count(), 130, "a command of 130 characters");
    let mut menu = command_menu(&cmd);
    let mut state = SelectState::default();
    let enter = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(enter.op, None, "enter opens the editor and sends nothing");
    assert_eq!(menu.editor.as_ref().map(|e| e.text.as_str()), Some(cmd.as_str()), "the editor holds the whole command");
    select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(menu.editor.is_none(), "esc closes the editor");
    select::on_key(&mut state, &mut menu, ctrl('o'));
    let buf = draw_menu(&menu, &state, 80, 24);
    let screen = rows_of(&buf);
    assert!(screen.iter().all(|r| !r.contains("tiger")), "the reader is open: {screen:#?}");
    assert!(flat(&buf).contains(&squeezed(&cmd)), "the reader shows the whole command: {screen:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(menu.editor.as_ref().map(|e| e.text.as_str()), Some(cmd.as_str()), "enter in the reader opens the editor with the whole value");
    let sent = select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert_eq!(sent.op, Some(act("steps", "cmd", "enter", Some(cmd.as_str()))), "the whole value is sent");
}

#[test]
fn help_wraps() {
    let items = [
        ("/model", "Choose the models for each role, one at a time, and see what each one costs before you pick it"),
        ("/settings", "Change how teff works: models, process, git, context and the way the screen looks, with a search over all of them"),
        ("/context", "Show what fills the context and how much of the window is still free for the next question you ask"),
    ];
    let rows: Vec<MenuRow> = items.iter().map(|&(cmd, what)| item(cmd, &[cmd, what])).collect();
    let mut menu = menu_of("screen-help", "Commands", rows, vec![plain_key("esc", "close")]);
    menu.columns.clear();
    for (cols, height) in [(60u16, 30u16), (80, 24), (120, 36)] {
        let buf = draw_menu(&menu, &SelectState::default(), cols, height);
        let screen = rows_of(&buf);
        assert!(screen.iter().all(|r| !r.contains(CUT)), "no cut sign at {cols} columns: {screen:#?}");
        let all = flat(&buf);
        for (cmd, what) in items {
            assert!(screen.iter().any(|r| r.contains(cmd)), "{cmd} is listed at {cols} columns: {screen:#?}");
            assert!(all.contains(&squeezed(what)), "the whole text of {cmd} is on the screen at {cols} columns: {screen:#?}");
        }
    }
    let mut state = SelectState::default();
    for expected in [1, 2] {
        select::on_key(&mut state, &mut menu, named(KeyCode::Down));
        assert_eq!(menu.selected, expected, "a wrapped row is one row for the arrows");
    }
}

fn stats_of(count: usize) -> StatsView {
    StatsView {
        menu: "context".into(),
        title: "Context".into(),
        bar: Vec::new(),
        keys: vec![plain_key("x", "export")],
        lines: numbered(count)
            .into_iter()
            .map(|label| StatsViewLine {
                key: label.clone(),
                section: false,
                label,
                value: vec![StatsSpan { text: "1".into(), tone: StatsTone::Plain }],
            })
            .collect(),
        footer: "enter on a line for its calls".into(),
        selected: None,
        tabs: tab_list(&["Session", "Project", "Everything"]),
        tab: 0,
        period: Some(slider(Some(1))),
    }
}

fn rows_with(buf: &Buffer, word: &str) -> usize {
    rows_of(buf).iter().filter(|r| r.contains(word)).count()
}

#[test]
fn rows_at_60x15() {
    let settings_rows: Vec<MenuRow> = numbered(14)
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let control = if i % 2 == 0 { toggle(true) } else { slider(Some(1)) };
            MenuRow { control: Some(control), ..item(&format!("s{i}"), &[name.as_str(), "x"]) }
        })
        .collect();
    let mut settings = menu_of("settings", "Settings", settings_rows, vec![plain_key("enter", "change")]);
    settings.tabs = tab_list(&["Essentials", "Models", "Work"]);
    let help_rows: Vec<MenuRow> = numbered(30).iter().map(|name| item(name, &[name.as_str(), "what it does"])).collect();
    let mut help = menu_of("screen-help", "Commands", help_rows, vec![plain_key("esc", "close")]);
    help.columns.clear();
    let model_rows: Vec<MenuRow> = numbered(20)
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let group = if i < 10 { "Anthropic" } else { "OpenAI" };
            MenuRow { group: Some(group.into()), hint: Some("200k  $$".into()), ..item(&format!("m{i}"), &[name.as_str()]) }
        })
        .collect();
    let mut models = menu_of("models", "Models", model_rows, vec![plain_key("enter", "use")]);
    models.tabs = tab_list(&["Lead", "Worker", "Planner"]);
    for menu in [settings, help, models] {
        let buf = draw_menu(&menu, &SelectState::default(), 60, 15);
        let shown = rows_with(&buf, "row ");
        assert!(shown >= usize::from(space::MIN_LIST), "{} at 60x15 shows {shown} list rows: {:#?}", menu.id, rows_of(&buf));
    }
    let buf = draw_stats(&stats_of(30), 60, 15);
    let shown = rows_with(&buf, "row ");
    assert!(shown >= usize::from(space::MIN_LIST), "context at 60x15 shows {shown} list rows: {:#?}", rows_of(&buf));
}

#[test]
fn more_row_and_paging() {
    let mut menu = list_menu("many", &numbered(30));
    let mut state = SelectState::default();
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    let shown = rows_with(&buf, "row ");
    let more = format!("+{} more", 30 - shown);
    let y = at(&screen, &more);
    let x = col_of(&buf, y, &more).expect("the count is drawn");
    assert!(is_fg(&buf, x, y, Token::Dim), "the count is dim: {screen:#?}");
    assert_eq!(Some(buf[(x, y)].bg), palette::surface(Token::Panel), "on the panel ground: {screen:#?}");
    assert!(y > at(&screen, &format!("row {:02}", shown - 1)), "under the last row that shows: {screen:#?}");
    for _ in 0..2 {
        let visible = rows_with(&draw_menu(&menu, &state, 100, 30), "row ");
        let before = menu.selected;
        select::on_key(&mut state, &mut menu, named(KeyCode::PageDown));
        assert_eq!(menu.selected, (before + visible).min(29), "page down moves by the rows that show ({visible})");
    }
    let visible = rows_with(&draw_menu(&menu, &state, 100, 30), "row ");
    let before = menu.selected;
    select::on_key(&mut state, &mut menu, named(KeyCode::PageUp));
    assert_eq!(menu.selected, before.saturating_sub(visible), "page up moves by the rows that show ({visible})");
}

#[test]
fn tabs_that_do_not_fit() {
    let labels = ["Essentials", "Models", "Work", "Git", "Context", "Screen", "Changed"];
    let tabbed = |open: usize| {
        let mut menu = menu_of("settings", "Settings", vec![item("r1", &["alpha", "x"])], vec![plain_key("enter", "open")]);
        menu.tabs = tab_list(&labels);
        menu.tab = open;
        menu
    };
    let buf = draw_menu(&tabbed(2), &SelectState::default(), 120, 36);
    let screen = rows_of(&buf);
    let y = at(&screen, "Essentials");
    let mut x = col_of(&buf, y, "Essentials").expect("the first tab is drawn");
    for (n, label) in labels.iter().enumerate() {
        assert_eq!(col_of(&buf, y, label), Some(x), "{label} stands 3 after the one before: {screen:#?}");
        let (open, bold) = (n == 2, buf[(x, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(open, bold, "only the open tab is bold: {screen:#?}");
        assert!(is_fg(&buf, x, y, if open { Token::Path } else { Token::Dim }), "the open tab is cyan, the others dim: {screen:#?}");
        x += width_of(label) + space::CELL;
    }
    assert!(!screen[usize::from(y)].contains('+'), "nothing is left out: {screen:#?}");
    let buf = draw_menu(&tabbed(0), &SelectState::default(), 60, 24);
    let screen = rows_of(&buf);
    let y = at(&screen, "Essentials");
    let x = col_of(&buf, y, "Essentials").expect("the open tab shows");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD) && is_fg(&buf, x, y, Token::Path), "the open tab is cyan and bold: {screen:#?}");
    let shown = labels.iter().filter(|l| screen[usize::from(y)].contains(**l)).count();
    assert!(shown < labels.len(), "not all of them fit: {screen:#?}");
    assert!(screen[usize::from(y)].contains(&format!("+{}", labels.len() - shown)), "`+N` stands for the rest: {screen:#?}");
    let buf = draw_menu(&tabbed(6), &SelectState::default(), 60, 24);
    let screen = rows_of(&buf);
    let y = at(&screen, "Changed");
    let x = col_of(&buf, y, "Changed").expect("the open tab shows");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD) && is_fg(&buf, x, y, Token::Path), "the last tab shows, cyan and bold: {screen:#?}");
    assert!(!screen[usize::from(y)].contains(CUT), "no tab is cut: {screen:#?}");
}

#[test]
fn key_row_form() {
    let menu = models_menu();
    let buf = draw_menu(&menu, &SelectState::default(), 100, 30);
    let screen = rows_of(&buf);
    let b = bounds(&buf);
    let keys = last_text_row(&screen);
    let gap = " ".repeat(usize::from(space::CELL));
    assert_eq!(screen[keys].trim(), format!("choose enter{gap}check ctrl+d"), "the word, then the key, 3 apart: {screen:#?}");
    let key_y = u16::try_from(keys).expect("a row index fits");
    let word = col_of(&buf, key_y, "choose").expect("the word is drawn");
    let key = col_of(&buf, key_y, "enter").expect("the key is drawn");
    assert!(!is_fg(&buf, word, key_y, Token::Dim), "the word is plain: {screen:#?}");
    assert!(is_fg(&buf, key, key_y, Token::Dim), "the key is dim: {screen:#?}");
    let title = at(&screen, "Models");
    assert_eq!(col_of(&buf, title, "esc"), Some(b.x0 + b.width() - space::IN - 3), "esc stands at the top right: {screen:#?}");
    let labels = ["open the selected item", "add something", "edit that one", "rename it", "save everything", "paths and globs", "type filter", "kill process"];
    let mut listed = vec![plain_key("enter", labels[0])];
    for (letter, label) in ["a", "e", "r", "s", "p", "t", "k"].iter().zip(&labels[1..]) {
        listed.push(plain_key(letter, label));
    }
    listed.push(plain_key("esc", "close"));
    let narrow = menu_of("narrow", "Narrow", vec![item("r1", &["alpha", "one"])], listed);
    let buf = draw_menu(&narrow, &SelectState::default(), 60, 30);
    let screen = rows_of(&buf);
    let row = screen[last_text_row(&screen)].trim().to_owned();
    assert!(row.starts_with("open the selected item enter"), "the first key stays: {screen:#?}");
    assert!(row.chars().count() <= usize::from(Size::of(60, 30).panel_w(Panel::Small) - 2 * space::IN), "the key row fits: {row:?}");
    assert!(!row.contains("esc"), "esc is not in the key row: {row:?}");
    let present: Vec<bool> = labels.iter().map(|l| row.contains(l)).collect();
    assert!(present.windows(2).all(|w| w[0] || !w[1]), "keys fall away from the right: {present:?}");
    assert!(!present[labels.len() - 1], "the last one is gone: {row:?}");
}

#[test]
fn answers_have_a_colour() {
    let mut menu = models_menu();
    let saved = "Effort is now high, for all projects";
    let mut state = SelectState { note: Some(saved.into()), ..SelectState::default() };
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    let y = at(&screen, saved);
    assert!(y > at(&screen, "delta"), "the answer stands under the list: {screen:#?}");
    assert!(usize::from(y) < last_text_row(&screen), "and above the key row: {screen:#?}");
    let x = col_of(&buf, y, saved).expect("the answer is drawn");
    assert!(is_fg(&buf, x, y, Token::Ok), "a saved answer is green: {screen:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Down));
    let screen = rows_of(&draw_menu(&menu, &state, 100, 30));
    assert!(screen.iter().all(|r| !r.contains(saved)), "the answer goes at the next key: {screen:#?}");
    let (what, why, next) = ("Test command was not changed", "A command cannot be empty.", "Type a program name, then its arguments.");
    state = SelectState { note: Some(format!("{what}\n{why}\n{next}")), refused: true, ..SelectState::default() };
    let buf = draw_menu(&menu, &state, 100, 30);
    let screen = rows_of(&buf);
    let from = usize::from(at(&screen, "delta")) + 1;
    let area = screen[from..last_text_row(&screen)].join("\n");
    let places: Vec<Option<usize>> = [what, why, next].iter().map(|part| area.find(part)).collect();
    assert!(places.iter().all(Option::is_some), "the three parts of a refusal are drawn: {screen:#?}");
    assert!(places[0] < places[1] && places[1] < places[2], "what, why, what is allowed: {screen:#?}");
    assert!(!area.contains(CUT), "nothing is cut: {screen:#?}");
    let y = at(&screen, what);
    let x = col_of(&buf, y, what).expect("the answer is drawn");
    assert!(is_fg(&buf, x, y, Token::Err), "a refusal is red: {screen:#?}");
}

#[test]
fn changed_and_on_both_show() {
    let rows = vec![
        item("r0", &["plain", "one"]),
        MenuRow { mark: RowMark::On, changed: true, ..item("r1", &["both", "anthropic/x"]) },
        MenuRow { changed: true, ..item("r2", &["changed-only", "medium"]) },
        MenuRow { mark: RowMark::On, ..item("r3", &["on-only", "two"]) },
    ];
    let menu = menu_of("values", "Values", rows, vec![plain_key("enter", "open")]);
    let buf = draw_menu(&menu, &SelectState::default(), 100, 30);
    let screen = rows_of(&buf);
    let b = bounds(&buf);
    let v = value_x(&b, 12);
    let mark_x = b.x0 + space::ROW_MARK;
    let (dot, dot_token) = marks::mark(Mark::Changed, false);
    let (tick, _) = marks::mark(Mark::Chosen, false);
    for label in ["both", "changed-only"] {
        let y = at(&screen, label);
        assert_eq!(buf[(mark_x, y)].symbol(), dot, "the dot stands in the mark column: {screen:#?}");
        assert!(is_fg(&buf, mark_x, y, dot_token), "the dot is yellow");
        assert!(buf[(v, y)].modifier.contains(Modifier::BOLD), "the value of a changed row is bold: {screen:#?}");
        assert!(!is_fg(&buf, v, y, Token::Dim), "and not dim: {screen:#?}");
    }
    let on = at(&screen, "on-only");
    assert_eq!(buf[(mark_x, on)].symbol(), tick, "a row that is only on has the tick: {screen:#?}");
    assert!(!buf[(v, on)].modifier.contains(Modifier::BOLD), "its value is not bold: {screen:#?}");
}

#[test]
fn height_stays_while_typing() {
    let names: Vec<String> = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "jolt"].iter().map(|n| (*n).to_owned()).collect();
    for (cols, rows) in [(100u16, 30u16), (60, 15)] {
        let mut menu = list_menu("search", &names);
        let mut state = SelectState::default();
        let same = |buf: &Buffer, b: &Bounds| {
            let now = bounds(buf);
            (now.x0, now.x1, now.y0, now.y1) == (b.x0, b.x1, b.y0, b.y1)
        };
        let first = bounds(&draw_menu(&menu, &state, cols, rows));
        type_text(&mut state, &mut menu, "jolt");
        let buf = draw_menu(&menu, &state, cols, rows);
        assert!(same(&buf, &first), "one hit keeps the panel at {cols}x{rows}: {:#?}", rows_of(&buf));
        type_text(&mut state, &mut menu, "zzz");
        let buf = draw_menu(&menu, &state, cols, rows);
        assert!(same(&buf, &first), "no hit keeps the panel at {cols}x{rows}: {:#?}", rows_of(&buf));
        let none = rows_of(&buf).iter().filter(|r| r.contains("No match for \"joltzzz\"")).count();
        assert_eq!(none, 1, "a list without hits says so in one row: {:#?}", rows_of(&buf));
        select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
        let buf = draw_menu(&menu, &state, cols, rows);
        assert!(same(&buf, &first), "back to the whole list keeps the panel at {cols}x{rows}: {:#?}", rows_of(&buf));
    }
    let mut event = menu_event("model", "Models", vec![item("r1", &["alpha", "one"])], vec![plain_key("enter", "choose")]);
    if let Event::Menu { search, .. } = &mut event {
        *search = Some(MenuSearch { query: String::new(), hint: "Search models".into() });
    }
    let engine = MenuState::from_event(&event).expect("an Event::Menu gives a menu");
    let screen = rows_of(&draw_menu(&engine, &SelectState::default(), 100, 30));
    assert!(screen.iter().any(|r| r.contains("Search models")), "the search field shows the words of its menu: {screen:#?}");
    assert!(screen.iter().all(|r| !r.contains("type to search")), "and not the general ones: {screen:#?}");
}

#[test]
fn esc_goes_one_step() {
    let cmd = command_of(130);
    let mut menu = command_menu(&cmd);
    let mut state = SelectState::default();
    type_text(&mut state, &mut menu, "t");
    assert_eq!(state.query, "t");
    let opened = select::on_key(&mut state, &mut menu, ctrl('o'));
    assert!(opened.op.is_none() && !opened.close);
    let screen = rows_of(&draw_menu(&menu, &state, 80, 24));
    assert!(screen.iter().all(|r| !r.contains("tiger")), "the reader is open: {screen:#?}");
    let reader = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(reader.op.is_none() && !reader.close, "the first esc closes the reader only");
    assert_eq!(state.query, "t", "the search text stays");
    let screen = rows_of(&draw_menu(&menu, &state, 80, 24));
    assert!(screen.iter().any(|r| r.contains("tiger")), "the list is back: {screen:#?}");
    select::on_key(&mut state, &mut menu, named(KeyCode::Enter));
    assert!(menu.editor.is_some(), "enter opens the editor");
    let editor = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(editor.op.is_none() && !editor.close, "the second esc closes the editor only");
    assert!(menu.editor.is_none());
    assert_eq!(state.query, "t", "the search text stays");
    let query = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert!(query.op.is_none() && !query.close, "the third esc clears the search text");
    assert!(state.query.is_empty());
    let last = select::on_key(&mut state, &mut menu, named(KeyCode::Esc));
    assert_eq!(last.op, Some(act("steps", "cmd", "esc", None)), "the fourth esc is sent");
    assert!(last.close, "and the menu closes");
}
