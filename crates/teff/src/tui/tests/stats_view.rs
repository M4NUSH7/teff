//! The `/stats` screen: rows at 80 and 50 columns, the colour tokens, the keys, the export
//! screen, and the live area and key routing in the app.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line as RLine;
use teff_core::protocol::{
    Event, MenuKey, MenuRow, Op, OutputStyle, PermissionMode, StatsSpan, StatsTone, StatsView, StatsViewLine,
};

use super::h43::frame_rows;
use super::*;
use crate::transcript::Style;
use crate::tui::app::App;
use crate::tui::{ShellInfo, palette, stats_view};

fn span(text: &str, tone: StatsTone) -> StatsSpan {
    StatsSpan { text: text.into(), tone }
}

fn title(label: &str) -> StatsViewLine {
    StatsViewLine { key: label.replace(' ', "_"), section: true, label: label.into(), value: Vec::new() }
}

fn stat(key: &str, label: &str, value: Vec<StatsSpan>) -> StatsViewLine {
    StatsViewLine { key: key.into(), section: false, label: label.into(), value }
}

fn key(k: &str, label: &str) -> MenuKey {
    MenuKey { key: k.into(), label: label.into(), prompt: None }
}

fn sample() -> StatsView {
    StatsView {
        menu: "stats".into(),
        title: "this session · since 14:02".into(),
        keys: vec![key("s", "scope"), key("w", "window"), key("x", "export")],
        lines: vec![
            title("spend"),
            stat("spend.total", "total", vec![span("$0.42", StatsTone::Plain)]),
            stat("spend.budget_today", "budget today", vec![span("$0.61 of $10.00 (shop-api)", StatsTone::Plain)]),
            title("cache"),
            stat("cache.hit_rate", "hit rate", vec![span("86%", StatsTone::Plain)]),
            stat(
                "cache.saved",
                "saved",
                vec![span("$1.20", StatsTone::Ok), span(" after write costs", StatsTone::Dim)],
            ),
            stat("cache.misses", "misses", vec![span("too short 123 · expired 45 · tools changed 6", StatsTone::Plain)]),
            title("calls"),
            stat("calls.failed", "failed", vec![span("3 (2.9%)", StatsTone::Warn)]),
            title("by agent"),
            stat(
                "by_agent.orchestrator",
                "orchestrator",
                vec![
                    span("$0.18", StatsTone::Plain),
                    span(" · ", StatsTone::Dim),
                    span("cache 91%", StatsTone::Plain),
                    span(" · ", StatsTone::Dim),
                    span("fails 1.0%", StatsTone::Warn),
                ],
            ),
        ],
        footer: "s scope · w window · x export · enter on a line for its calls".into(),
        selected: None,
        ..StatsView::default()
    }
}

fn export_screen() -> StatsView {
    let path = |p: &str| {
        stat("export.file", "", vec![span("✓", StatsTone::Ok), span(" ", StatsTone::Plain), span(p, StatsTone::Path)])
    };
    StatsView {
        menu: "stats".into(),
        title: "this session · since 14:02".into(),
        keys: vec![key("esc", "back")],
        lines: vec![
            stat("export.title", "", vec![span("Export everything", StatsTone::Plain), span(" · this session", StatsTone::Dim)]),
            stat("export.count", "", vec![span("every section, every agent and model, and each of the 37 calls", StatsTone::Dim)]),
            path("/h/exports/stats-session-9f3c-today-2026-10-23.csv"),
            path("/h/exports/stats-session-9f3c-today-2026-10-23.json"),
        ],
        footer: "esc back · teff stats --json does the same without the TUI".into(),
        selected: None,
        ..StatsView::default()
    }
}

fn rows(lines: &[RLine<'static>]) -> Vec<String> {
    lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect()
}

fn plain_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn action(menu: &str, row: Option<&str>, key: &str) -> Op {
    Op::MenuAction { menu: menu.into(), row: row.map(String::from), key: key.into(), input: None }
}

#[test]
fn eighty_columns_match_the_mockup() {
    let got = rows(&stats_view::lines(&sample(), 80));
    let expected = [
        "stats this session · since 14:02                     s scope  w window  x export",
        "spend",
        "total             $0.42",
        "budget today      $0.61 of $10.00 (shop-api)",
        "",
        "cache",
        "hit rate          86%",
        "saved             $1.20 after write costs",
        "misses            too short 123 · expired 45 · tools changed 6",
        "",
        "calls",
        "failed            3 (2.9%)",
        "",
        "by agent",
        "orchestrator      $0.18 · cache 91% · fails 1.0%",
        "s scope · w window · x export · enter on a line for its calls",
    ];
    assert_eq!(got, expected);
}

#[test]
fn fifty_columns_wrap_the_hints_and_the_long_values_under_the_label() {
    let got = rows(&stats_view::lines(&sample(), 50));
    let expected = [
        "stats this session · since 14:02",
        "s scope  w window  x export",
        "spend",
        "total             $0.42",
        "budget today      $0.61 of $10.00 (shop-api)",
        "",
        "cache",
        "hit rate          86%",
        "saved             $1.20 after write costs",
        "misses",
        "  too short 123 · expired 45 · tools changed 6",
        "",
        "calls",
        "failed            3 (2.9%)",
        "",
        "by agent",
        "orchestrator      $0.18 · cache 91% · fails 1.0%",
        "s scope · w window · x export · enter on a line for its calls",
    ];
    assert_eq!(got, expected);
    assert!(got.iter().all(|r| r.chars().count() <= 62));
    // a value wider than the room breaks across rows, each indented under the label
    let narrow = rows(&stats_view::lines(&sample(), 30));
    let at = narrow.iter().position(|r| r == "misses").unwrap();
    assert_eq!(narrow[at + 1], "  too short 123 · expired 45 ·");
    assert_eq!(narrow[at + 2], "  tools changed 6");
}

#[test]
fn the_colours_follow_the_tokens_and_plain_numbers_have_none() {
    let lines = stats_view::lines(&sample(), 80);
    let style_of = |row: usize, col: usize| lines[row].spans[col].style;
    // header: `stats` bold, the title dim, the key letters primary
    assert_eq!(lines[0].spans[0].style, palette::style(Style::Bold));
    assert_eq!(lines[0].spans[1].style, palette::style(Style::Dim));
    let letters: Vec<_> = lines[0].spans.iter().filter(|s| matches!(s.content.as_ref(), "s" | "w" | "x")).collect();
    assert_eq!(letters.len(), 3);
    assert!(letters.iter().all(|s| s.style == palette::style(Style::Primary)));
    // section titles: primary and bold
    let primary_bold = palette::style(Style::Primary).add_modifier(ratatui::style::Modifier::BOLD);
    assert_eq!(style_of(1, 0), primary_bold);
    assert_eq!(style_of(5, 0), primary_bold);
    // labels dim; plain numbers carry no style of their own
    assert_eq!(style_of(3, 0), palette::style(Style::Dim));
    assert_eq!(style_of(3, 1), palette::style(Style::Plain));
    // `saved`: ok, then dim; the failed percent is warn; the footer is dim
    assert_eq!(style_of(7, 1), palette::style(Style::Ok));
    assert_eq!(style_of(7, 2), palette::style(Style::Dim));
    assert_eq!(style_of(11, 1), palette::style(Style::Warn));
    assert_eq!(lines[14].spans[2].style, palette::style(Style::Dim), "the separator dots");
    assert_eq!(lines[14].spans[5].style, palette::style(Style::Warn), "fails above 2.5%");
    assert_eq!(lines.last().unwrap().spans[0].style, palette::style(Style::Dim));
}

#[test]
fn the_selected_line_is_reversed_and_defaults_to_the_first_number() {
    let mut view = sample();
    let reversed = |lines: &[RLine<'static>], row: usize| {
        lines[row].spans.iter().all(|s| s.style.add_modifier.contains(ratatui::style::Modifier::REVERSED))
    };
    let lines = stats_view::lines(&view, 80);
    assert!(reversed(&lines, 2), "total is first");
    assert!(!reversed(&lines, 3) && !reversed(&lines, 1));
    view.selected = Some("calls.failed".into());
    let lines = stats_view::lines(&view, 80);
    assert!(reversed(&lines, 11));
    assert!(!reversed(&lines, 2));
    // the tone survives under the reverse
    assert_eq!(lines[11].spans[1].style.fg, palette::style(Style::Warn).fg);
}

#[test]
fn up_and_down_skip_the_titles_and_stop_at_the_ends() {
    let mut v = sample();
    let down = |v: &mut StatsView| {
        assert_eq!(stats_view::on_key(v, plain_key(KeyCode::Down)), None);
        v.selected.clone().unwrap()
    };
    assert_eq!(down(&mut v), "spend.budget_today");
    assert_eq!(down(&mut v), "cache.hit_rate", "past the `cache` title");
    for expected in ["cache.saved", "cache.misses", "calls.failed", "by_agent.orchestrator", "by_agent.orchestrator"] {
        assert_eq!(down(&mut v), expected);
    }
    for expected in ["calls.failed", "cache.misses"] {
        assert_eq!(stats_view::on_key(&mut v, plain_key(KeyCode::Up)), None);
        assert_eq!(v.selected.as_deref(), Some(expected));
    }
    v.selected = Some("spend.total".into());
    stats_view::on_key(&mut v, plain_key(KeyCode::Up));
    assert_eq!(v.selected.as_deref(), Some("spend.total"));
}

#[test]
fn listed_keys_enter_and_esc_send_menu_actions_with_the_selected_line() {
    let mut v = sample();
    v.selected = Some("calls.failed".into());
    let press = |v: &mut StatsView, c: KeyCode| stats_view::on_key(v, plain_key(c));
    for k in ["s", "w", "x"] {
        let c = k.chars().next().unwrap();
        assert_eq!(press(&mut v, KeyCode::Char(c)), Some(action("stats", Some("calls.failed"), k)));
    }
    assert_eq!(press(&mut v, KeyCode::Enter), Some(action("stats", Some("calls.failed"), "enter")));
    assert_eq!(press(&mut v, KeyCode::Esc), Some(action("stats", Some("calls.failed"), "esc")));
    assert_eq!(press(&mut v, KeyCode::Char('q')), None, "a key the screen does not list");
    let ctrl = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
    assert_eq!(stats_view::on_key(&mut v, ctrl), Some(action("stats", Some("calls.failed"), "s")), "ctrl+s is the listed `s`");
}

#[test]
fn the_export_screen_matches_the_mockup_and_has_only_esc() {
    let mut v = export_screen();
    let got = rows(&stats_view::lines(&v, 80));
    assert_eq!(got[0], format!("{:<72}esc back", "stats this session · since 14:02"));
    assert_eq!(got[1], "Export everything · this session");
    assert_eq!(got[2], "every section, every agent and model, and each of the 37 calls");
    assert_eq!(got[3], "✓ /h/exports/stats-session-9f3c-today-2026-10-23.csv");
    assert_eq!(got[4], "✓ /h/exports/stats-session-9f3c-today-2026-10-23.json");
    assert_eq!(got[5], "esc back · teff stats --json does the same without the TUI");
    let lines = stats_view::lines(&v, 80);
    assert_eq!(lines[3].spans[0].style, palette::style(Style::Ok));
    assert_eq!(lines[3].spans[2].style, palette::style(Style::Path));
    // nothing to select: Enter and the number keys do nothing, Esc goes back
    assert_eq!(stats_view::on_key(&mut v, plain_key(KeyCode::Enter)), None);
    assert_eq!(stats_view::on_key(&mut v, plain_key(KeyCode::Char('s'))), None);
    assert_eq!(stats_view::on_key(&mut v, plain_key(KeyCode::Esc)), Some(action("stats", None, "esc")));
}

#[test]
fn a_window_keeps_the_header_and_footer_and_scrolls_to_the_selection() {
    let mut v = sample();
    let all = stats_view::lines(&v, 80);
    assert_eq!(stats_view::window(&v, 80, 40), all, "room enough: every row");
    let few = stats_view::window(&v, 80, 8);
    assert_eq!(few.len(), 8);
    assert_eq!(rows(&few)[0], rows(&all)[0]);
    assert_eq!(rows(&few)[1], "spend", "the top while the first line is selected");
    assert_eq!(rows(&few).last(), rows(&all).last());
    v.selected = Some("by_agent.orchestrator".into());
    let few = rows(&stats_view::window(&v, 80, 8));
    assert_eq!(few.len(), 8);
    assert!(few.contains(&"orchestrator      $0.18 · cache 91% · fails 1.0%".to_string()), "{few:?}");
    assert!(!few.contains(&"spend".to_string()));
}

// ---- in the app ----

fn app() -> App {
    let mut app = App::new(&ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
    });
    app.full = true;
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    app
}

fn live(app: &App) -> Vec<String> {
    frame_rows(app, 80, 40)
}

/// The first row whose text starts with `text`.
fn row_with(rows: &[String], text: &str) -> Option<usize> {
    rows.iter().position(|r| r.trim_start().starts_with(text))
}

#[test]
fn the_view_takes_the_live_area_and_the_keys_until_the_engine_closes_it() {
    let mut app = app();
    app.on_event(&Event::StatsView { view: sample() });
    let shown = live(&app);
    let title = row_with(&shown, "this session · since 14:02").expect("the title");
    let spend = row_with(&shown, "spend").expect("the first section");
    let footer = row_with(&shown, "s scope · w window").expect("the footer");
    assert!(title < spend && spend < footer, "{shown:#?}");
    assert!(shown[footer + 1].contains("scope ctrl+s   window ctrl+w   export ctrl+x"), "the keys close the panel: {shown:#?}");

    // keys reach the screen, not the input
    let down = app.on_key(plain_key(KeyCode::Down), Instant::now());
    assert!(down.ops.is_empty());
    assert_eq!(app.stats.as_ref().unwrap().selected.as_deref(), Some("spend.budget_today"));
    let w = app.on_key(plain_key(KeyCode::Char('w')), Instant::now());
    assert_eq!(w.ops, vec![action("stats", Some("spend.budget_today"), "w")]);
    assert!(app.input.is_empty(), "no typing into the hidden input");

    // a new screen replaces it and keeps the cursor on the same line
    let mut next = sample();
    next.title = "project shop-api · last 7 days".into();
    app.on_event(&Event::StatsView { view: next });
    let shown = live(&app);
    assert!(row_with(&shown, "project shop-api · last 7 days").is_some(), "{shown:#?}");
    assert!(row_with(&shown, "this session").is_none(), "{shown:#?}");
    assert_eq!(app.stats.as_ref().unwrap().selected.as_deref(), Some("spend.budget_today"));
    // a screen that names its line wins
    let mut named = sample();
    named.selected = Some("calls.failed".into());
    app.on_event(&Event::StatsView { view: named });
    assert_eq!(app.stats.as_ref().unwrap().selected.as_deref(), Some("calls.failed"));

    // esc goes to the engine and the screen stays until it answers
    let esc = app.on_key(plain_key(KeyCode::Esc), Instant::now());
    assert_eq!(esc.ops, vec![action("stats", Some("calls.failed"), "esc")]);
    assert!(app.stats.is_some());
    app.on_event(&Event::MenuClosed { menu: "stats".into() });
    assert!(app.stats.is_none());
    let shown = live(&app);
    assert!(row_with(&shown, "spend").is_none() && row_with(&shown, "this session").is_none(), "{shown:#?}");
}

#[test]
fn a_menu_over_the_view_takes_the_keys_and_the_view_returns_under_it() {
    let mut app = app();
    app.on_event(&Event::StatsView { view: sample() });
    app.on_event(&Event::Menu {
        menu: "stats.calls".into(),
        title: "calls · failed".into(),
        columns: vec!["time".into(), "agent".into()],
        rows: vec![MenuRow { key: "0".into(), cells: vec!["10:00".into(), "orchestrator".into()], dim: false, ..MenuRow::default() }],
        keys: vec![MenuKey { key: "esc".into(), label: "back".into(), prompt: None }],
        footer: Some("1 of 1 calls".into()),
        selected: None,
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    let shown = live(&app);
    assert!(row_with(&shown, "calls · failed").is_some(), "{shown:#?}");
    assert!(row_with(&shown, "this session").is_none(), "the menu stands over the numbers: {shown:#?}");
    let esc = app.on_key(plain_key(KeyCode::Esc), Instant::now());
    assert_eq!(esc.ops, vec![action("stats.calls", Some("0"), "esc")]);
    assert!(app.menu.is_none());
    let shown = live(&app);
    assert!(row_with(&shown, "this session · since 14:02").is_some(), "the numbers are back: {shown:#?}");
}

#[test]
fn the_view_makes_room_in_the_viewport_and_hides_the_input() {
    let mut app = app();
    let filled = |rows: &[String]| rows.iter().filter(|r| !r.is_empty()).count();
    let before = frame_rows(&app, 80, 50);
    app.on_event(&Event::StatsView { view: sample() });
    let during = frame_rows(&app, 80, 50);
    assert!(filled(&during) > filled(&before) + 10, "{before:#?}{during:#?}");
    assert!(row_with(&during, "orchestrator").is_some(), "every line fits: {during:#?}");
    // under the floor only the notice shows; on the shortest frame a scrolled window, not an overflow
    assert!(frame_rows(&app, 80, 14)[0].starts_with("Terminal too small"));
    let short = frame_rows(&app, 80, 15);
    assert!(row_with(&short, "this session · since 14:02").is_some(), "{short:#?}");
    assert!(short.iter().any(|r| r.contains("scope ctrl+s")), "{short:#?}");
    assert!(row_with(&short, "orchestrator").is_none(), "{short:#?}");
    // closing it gives the prompt back
    app.on_event(&Event::MenuClosed { menu: "stats".into() });
    assert_eq!(frame_rows(&app, 80, 50), before);
}
