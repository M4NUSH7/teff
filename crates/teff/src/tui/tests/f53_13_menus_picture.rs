//! Tests of the menus as in the picture: the keys of help, the context panel, the model key row, the settings help row.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;
use teff_core::protocol::{BarPart, Event, MenuKey, MenuRow, MenuTab, StatsSpan, StatsTone, StatsView, StatsViewLine};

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

fn draw_menu(menu: &MenuState, w: u16, h: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, &SelectState::default())).unwrap();
    rows_of(terminal.backend().buffer())
}

fn draw_stats(view: &StatsView, w: u16, h: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw_stats(f, Rect::new(0, 0, w, h), view)).unwrap();
    rows_of(terminal.backend().buffer())
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect()
}

/// The index of the first row that holds `needle`.
fn at(rows: &[String], needle: &str) -> usize {
    rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("no row holds {needle:?}: {rows:#?}"))
}

fn text_of(line: &RLine<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn dim_row(key: &str, text: &str) -> MenuRow {
    MenuRow { dim: true, ..menu_row(key, &[text]) }
}

// ---- behaviour 1: the keys of help ----

/// A heading and the keys under it.
type Group = (&'static str, &'static [(&'static str, &'static str)]);

/// The rows the keys of help are made of: a heading, its keys, a blank row before every heading but the first.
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
fn the_keys_of_help_stand_in_four_groups_without_a_search_row() {
    let rows = draw_menu(&help_keys(), 120, 36);
    let tabs = at(&rows, "Keys   Commands");
    let heads: Vec<usize> = ["Writing", "Screen", "Control", "In every menu"].iter().map(|h| at(&rows, h)).collect();
    assert!(heads.windows(2).all(|w| w[0] < w[1]), "the headings stand in order: {rows:#?}");
    assert_eq!(heads[0], tabs + 2, "the first heading follows the tabs after one blank row: {rows:#?}");
    for at_row in &heads[1..] {
        assert!(rows[at_row - 1].trim().is_empty(), "a blank row before a heading: {rows:#?}");
    }
    assert!(rows.iter().all(|r| !r.contains("to search")), "the keys of help have no search row: {rows:#?}");
}

#[test]
fn the_keys_of_help_show_five_rows_at_60x15() {
    let rows = draw_menu(&help_keys(), 60, 15);
    let names: Vec<String> = key_rows().iter().filter(|r| !r.dim).map(|r| r.key.clone()).collect();
    let starts = |row: &String| names.iter().any(|name| row.trim_start().strip_prefix(name.as_str()).is_some_and(|rest| rest.starts_with(' ')));
    let keys = rows.iter().filter(|r| starts(r)).count();
    assert!(keys >= 5, "{keys} key rows at 60x15: {rows:#?}");
    assert!(rows.iter().all(|r| !r.contains("to search")), "no search row at 60x15: {rows:#?}");
}

// ---- behaviours 2 and 3: the context ----

fn stats_line(key: &str, section: bool, label: &str, text: &str) -> StatsViewLine {
    StatsViewLine { key: key.to_owned(), section, label: label.to_owned(), value: vec![StatsSpan { text: text.to_owned(), tone: StatsTone::Plain }] }
}

fn part(label: &str, tokens: u64, permille: u16, tone: StatsTone) -> BarPart {
    BarPart { label: label.to_owned(), tokens, permille, tone }
}

fn bar_parts() -> Vec<BarPart> {
    vec![
        part("Messages", 42_000, 210, StatsTone::Plain),
        part("Tool results", 33_000, 165, StatsTone::Shell),
        part("Files and instructions", 17_000, 85, StatsTone::Ok),
        part("Tools", 13_000, 65, StatsTone::Agent),
        part("System prompt", 8_700, 44, StatsTone::Path),
        part("Memory", 5_000, 25, StatsTone::Warn),
        part("Vocabulary", 3_700, 19, StatsTone::Number),
        part("Free", 76_000, 380, StatsTone::Line),
    ]
}

/// What the engine sends for `/context` on the full screen: every section of the report, with the bar.
fn context_view() -> StatsView {
    let mut lines = vec![stats_line("context", true, "context", "")];
    for label in ["Messages", "Tool results"] {
        lines.push(stats_line(&format!("context.{label}"), false, label, "1k"));
    }
    lines.push(stats_line("context.total", false, "total", "124k of 200k tokens   shrinks by itself at 60%"));
    lines.push(stats_line("spend", true, "spend", ""));
    for (key, label, value) in [
        ("spend.session", "this session", "$0.18"),
        ("spend.budget", "budget of a run", "$5.00"),
        ("spend.total", "total", "$0.18"),
        ("spend.today", "budget today", "$0.18 of $5.00"),
        ("spend.call", "per call", "$0.01"),
        ("spend.cache", "read from the cache", "0%"),
    ] {
        lines.push(stats_line(key, false, label, value));
    }
    lines.push(stats_line("cache", true, "cache", ""));
    lines.push(stats_line("cache.hit", false, "hit rate", "0%"));
    lines.push(stats_line("calls", true, "calls", ""));
    lines.push(stats_line("calls.model", false, "model calls", "4"));
    StatsView {
        menu: "context".into(),
        title: "this session \u{b7} since 03:41".into(),
        keys: Vec::new(),
        lines,
        footer: String::new(),
        selected: None,
        tabs: ["Session", "Project", "Everything"].iter().map(|l| MenuTab { label: (*l).to_owned(), run: format!("context {l}") }).collect(),
        tab: 0,
        period: None,
        bar: bar_parts(),
    }
}

#[test]
fn the_context_lines_stay_selectable_on_the_inline_screen() {
    let view = context_view();
    let (inline, picked) = stats_view::body(&view, 60, false);
    let picked = picked.expect("a line is selected inline");
    assert!(text_of(&inline[picked]).starts_with("Messages"), "the first context line is selected inline: {:?}", inline.iter().map(text_of).collect::<Vec<_>>());
    let (overlay, picked) = stats_view::body(&view, 60, true);
    let picked = picked.expect("a line is selected in the overlay");
    assert!(!text_of(&overlay[picked]).contains("Messages"), "the overlay leaves the context lines out: {:?}", overlay.iter().map(text_of).collect::<Vec<_>>());
}

#[test]
fn the_context_panel_has_its_title_and_only_the_spend_of_the_picture() {
    let rows = draw_stats(&context_view(), 120, 36);
    assert!(rows.iter().any(|r| r.contains("Context and cost")), "the title: {rows:#?}");
    assert!(rows.iter().all(|r| !r.contains("since 03:41")), "the title of the report is not drawn: {rows:#?}");
    for label in ["This session", "Budget of a run", "Read from the cache"] {
        assert!(rows.iter().any(|r| r.trim_start().starts_with(label)), "{label}: {rows:#?}");
    }
    for other in ["Total", "Budget today", "Per call", "Cache", "Hit rate", "Calls", "Model calls"] {
        assert!(rows.iter().all(|r| !r.trim_start().starts_with(other)), "no `{other}` row: {rows:#?}");
    }
    assert!(rows.iter().all(|r| !r.contains(" more")), "no `+N more`: {rows:#?}");
    let title = at(&rows, "Context and cost");
    let keys = at(&rows, "scope tab");
    assert_eq!(title, 7, "the panel top is the picture's: {rows:#?}");
    assert_eq!(keys - title, 21, "the panel height is the picture's (24 rows): {rows:#?}");
}

// ---- behaviour 4: the model key row ----

#[test]
fn the_model_key_row_starts_with_use_enter_and_role_tab() {
    let rows: Vec<MenuRow> = (0..4).map(|i| menu_row(&format!("m{i}"), &[format!("model-{i}").as_str(), "128k"])).collect();
    let keys = vec![plain_key("enter", "use"), plain_key("ctrl+s", "this session"), plain_key("ctrl+e", "effort"), plain_key("esc", "close")];
    let menu = menu_of("model", "Models", rows, keys, &["Lead", "Worker", "Planner"]);
    let shown = draw_menu(&menu, 120, 36);
    let row = &shown[at(&shown, "role tab")];
    assert!(row.trim_start().starts_with("use enter   role tab"), "{row:?}");
    assert!(row.contains("this session ctrl+s"), "the other keys follow: {row:?}");
    assert!(shown.iter().all(|r| !r.contains("saves to the file")), "no sentence row under the list: {shown:#?}");
}

// ---- behaviour 5: the settings list at 60x15 ----

fn settings_menu() -> MenuState {
    let helps = [
        "Pick a ready-made workflow to start from",
        "A much longer help that needs three rows of forty-eight columns to be read whole, and is cut under a short screen",
    ];
    let rows: Vec<MenuRow> = (0..10)
        .map(|i| MenuRow { help: Some(helps[usize::from(i == 3)].to_owned()), ..menu_row(&format!("s{i}"), &[format!("row {i:02}").as_str(), "x"]) })
        .collect();
    menu_of("settings", "Settings", rows, vec![plain_key("enter", "change")], &["Essentials", "Models", "Work"])
}

#[test]
fn the_settings_list_at_60x15_keeps_seven_rows_and_one_help_row() {
    let rows = draw_menu(&settings_menu(), 60, 15);
    let listed = rows.iter().filter(|r| r.contains("row ")).count();
    assert_eq!(listed, 7, "7 list rows: {rows:#?}");
    assert!(rows.iter().any(|r| r.trim() == "+3 more"), "+3 more: {rows:#?}");
    let help = at(&rows, "Pick a ready-made");
    assert!(rows[help + 1].contains("group tab"), "the key row follows the help row, no blank row between: {rows:#?}");
}
