//! Menus and `/` completion: the table, selection, key legend, prompt (masked when secret),
//! in-place redraw, Tab completion, and the colour rule.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use teff_core::protocol::{
    ApprovalDecision, Event, MenuKey, MenuPrompt, MenuRow, Op, OutputStyle,
    PermissionMode, RequestId,
};

use super::*;
use crate::transcript::Builder;
use crate::tui::app::App;
use crate::tui::{Screen, ShellInfo, view};

pub(super) fn config_menu(selected: Option<&str>, value: &str) -> Event {
    Event::Menu {
        menu: "config".into(),
        title: "Config".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows: vec![
            row("context.compact_at", &["context.compact_at", value, "default"]),
            row("general.output_style", &["general.output_style", "efficient", "default"]),
            row("subagents.max", &["subagents.max", "3", "global"]),
        ],
        keys: vec![
            MenuKey {
                key: "e".into(),
                label: "edit".into(),
                prompt: Some(MenuPrompt {
                    label: "value".into(),
                    initial: "{cell:1}".into(),
                    secret: false,
                    ..MenuPrompt::default()
                }),
            },
            plain_key("space", "toggle"),
            plain_key("esc", "close"),
        ],
        footer: Some("edits go to the global file".into()),
        selected: selected.map(str::to_owned),
        search: None, empty: None, tabs: vec![], tab: 0,
    }
}

pub(super) fn draw(app: &App, width: u16, height: u16) -> (Screen<TestBackend>, Vec<String>) {
    let mut screen = Screen::new(TestBackend::new(width, height)).unwrap();
    screen.draw(app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    (screen, rows)
}

#[test]
fn a_menu_replaces_the_live_area_with_a_table() {
    let mut app = app();
    assert!(app.on_event(&config_menu(None, "0.6")).is_empty(), "a menu adds nothing to the scrollback");
    let (_screen, rows) = draw(&app, 80, 24);
    let at = rows.iter().position(|r| r == "Config").expect("the title");
    assert!(rows[at + 1].contains("key") && rows[at + 1].contains("value") && rows[at + 1].contains("source"));
    assert!(rows[at + 2].contains("context.compact_at") && rows[at + 2].contains("0.6") && rows[at + 2].contains("default"));
    assert!(rows[at + 3].contains("general.output_style"));
    assert!(rows[at + 4].contains("subagents.max") && rows[at + 4].contains("global"));
    assert_eq!(rows[at + 5], "edits go to the global file");
    assert_eq!(rows[at + 6], "[e] edit  [space] toggle  [esc] close");
}

#[test]
fn the_selected_row_is_reversed_and_headers_are_dim_and_nothing_has_colour() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    let (screen, rows) = draw(&app, 80, 24);
    let backend = screen.backend();
    let buffer = backend.buffer();
    let at = rows.iter().position(|r| r == "Config").unwrap();
    let cell = |row: usize, col: usize| &buffer[(col as u16, row as u16)];
    assert!(cell(at, 0).modifier.contains(ratatui::style::Modifier::BOLD), "title bold");
    // dim is the `dim` token (ADR 0007)
    let dim = crate::tui::palette::style(crate::transcript::Style::Dim).fg.unwrap();
    assert_eq!(cell(at + 1, 1).fg, dim, "headers dim");
    assert!(cell(at + 2, 1).modifier.contains(ratatui::style::Modifier::REVERSED), "selected row reversed");
    assert!(!cell(at + 3, 1).modifier.contains(ratatui::style::Modifier::REVERSED));
    // the menu's own rows set no colour but dim (the input frame and the mode line have theirs)
    let width = usize::from(buffer.area.width);
    for (i, c) in buffer.content.iter().enumerate() {
        if !(at..=at + 6).contains(&(i / width)) {
            continue;
        }
        assert!(c.fg == Color::Reset || c.fg == dim, "{c:?}");
        assert_eq!(c.bg, Color::Reset, "{c:?}");
    }
}

#[test]
fn up_and_down_move_the_selection_and_a_key_sends_the_selected_row() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    assert!(press(&mut app, KeyCode::Down).is_empty());
    assert!(press(&mut app, KeyCode::Down).is_empty());
    assert!(press(&mut app, KeyCode::Down).is_empty(), "stops at the last row");
    let ops = press(&mut app, KeyCode::Char(' '));
    assert_eq!(
        ops,
        [Op::MenuAction {
            menu: "config".into(),
            row: Some("subagents.max".into()),
            key: "space".into(),
            input: None
        }]
    );
    press(&mut app, KeyCode::Up);
    let ops = press(&mut app, KeyCode::Char(' '));
    assert!(matches!(&ops[0], Op::MenuAction { row: Some(r), .. } if r == "general.output_style"));
    // a key the menu does not list does nothing
    assert!(press(&mut app, KeyCode::Char('z')).is_empty());
}

#[test]
fn esc_closes_the_menu_and_tells_the_engine() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    let ops = press(&mut app, KeyCode::Esc);
    assert_eq!(
        ops,
        [Op::MenuAction {
            menu: "config".into(),
            row: Some("context.compact_at".into()),
            key: "esc".into(),
            input: None
        }]
    );
    assert!(app.menu.is_none());
    // the engine's MenuClosed that follows changes nothing
    assert!(app.on_event(&Event::MenuClosed { menu: "config".into() }).is_empty());
    type_text(&mut app, "hi");
    assert_eq!(app.input.text(), "hi", "the input is back");
}

#[test]
fn a_newer_menu_with_the_same_id_redraws_in_place() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Down);
    // the same menu again with a changed value: the cursor stays on its row
    app.on_event(&config_menu(None, "0.5"));
    let (_s, rows) = draw(&app, 80, 24);
    assert!(rows.iter().any(|r| r.contains("context.compact_at") && r.contains("0.5")));
    let ops = press(&mut app, KeyCode::Char(' '));
    assert!(matches!(&ops[0], Op::MenuAction { row: Some(r), .. } if r == "general.output_style"));
    // a menu that names a row puts the cursor there
    app.on_event(&config_menu(Some("subagents.max"), "0.5"));
    let ops = press(&mut app, KeyCode::Char(' '));
    assert!(matches!(&ops[0], Op::MenuAction { row: Some(r), .. } if r == "subagents.max"));
    // a different id replaces it
    let mut other = config_menu(None, "0.5");
    if let Event::Menu { menu, title, .. } = &mut other {
        *menu = "resume".into();
        *title = "Resume".into();
    }
    app.on_event(&other);
    assert_eq!(app.menu.as_ref().unwrap().id, "resume");
}

#[test]
fn a_long_menu_scrolls_to_keep_the_selection_in_view() {
    let mut app = app();
    let rows: Vec<MenuRow> = (0..40).map(|i| row(&format!("k{i}"), &[&format!("key{i}"), "v", "default"])).collect();
    app.on_event(&Event::Menu {
        menu: "config".into(),
        title: "Config".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows,
        keys: vec![plain_key("esc", "close")],
        footer: None,
        selected: None,
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    for _ in 0..30 {
        press(&mut app, KeyCode::Down);
    }
    let (_s, screen) = draw(&app, 80, 30);
    assert!(screen.iter().any(|r| r.contains("key30")), "{screen:?}");
    assert!(!screen.iter().any(|r| r.contains("key0 ")), "{screen:?}");
    let menu = app.menu.as_ref().unwrap();
    assert!(menu.lines(80, usize::from(crate::tui::menu::MAX_MENU)).len() <= usize::from(crate::tui::menu::MAX_MENU));
}

fn long_menu(rows: usize) -> App {
    let mut app = app();
    let rows: Vec<MenuRow> = (0..rows).map(|i| row(&format!("k{i}"), &[&format!("key{i}"), "v", "default"])).collect();
    app.on_event(&Event::Menu {
        menu: "config".into(),
        title: "Config".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows,
        keys: vec![plain_key("esc", "close")],
        footer: Some("3 settings".into()),
        selected: None,
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    app
}

#[test]
fn a_menu_given_fewer_rows_keeps_its_frame_shows_what_fits_and_counts_the_rest() {
    let mut app = long_menu(40);
    for rows in [8, 10, 14] {
        let lines = menu_text_rows(&app, 80, rows);
        // title, column header, the data rows, footer, key legend
        assert_eq!(lines.len(), rows, "{rows} rows: {lines:?}");
        assert_eq!(lines[0], "Config");
        assert!(lines[1].ends_with("source"), "{lines:?}");
        let more = 40 - (rows - 4);
        assert_eq!(lines[rows - 2], format!("3 settings \u{b7} {more} more"), "{rows} rows: {lines:?}");
        assert_eq!(lines[rows - 1], "[esc] close");
    }
    // never fewer than 3 data rows, however little room the view has
    assert_eq!(menu_text_rows(&app, 80, 1).len(), 4 + 3);
    // the selected row stays in view
    for _ in 0..25 {
        press(&mut app, KeyCode::Down);
    }
    let lines = menu_text_rows(&app, 80, 8);
    assert!(lines.iter().any(|r| r.contains("key25 ")), "{lines:?}");
    assert!(lines.last().is_some_and(|l| l == "[esc] close"), "{lines:?}");
}

#[test]
fn a_menu_that_fits_has_no_more_note() {
    let app = long_menu(5);
    let lines = menu_text_rows(&app, 80, 14);
    assert_eq!(lines.len(), 4 + 5);
    assert_eq!(lines[lines.len() - 2], "3 settings");
}

// ---- /mode follows ----

#[test]
fn the_bar_follows_mode_changed_and_nothing_else() {
    let mut app = app();
    type_text(&mut app, "/mode auto");
    app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(app.mode, PermissionMode::Manual, "the bar waits for the engine");
    app.on_event(&Event::ModeChanged { mode: PermissionMode::Auto });
    assert_eq!(app.mode, PermissionMode::Auto);

    // a refused switch: an error, no event, the bar stays, however late the error is
    let mut refused = app_in(PermissionMode::Manual);
    type_text(&mut refused, "/mode auto");
    refused.on_key(key(KeyCode::Enter), Instant::now());
    refused.tick(Instant::now() + std::time::Duration::from_secs(3));
    refused.on_event(&Event::Error { message: "no".into() });
    assert_eq!(refused.mode, PermissionMode::Manual);

    // yolo asks first; answering moves nothing, the engine's event does
    let mut yolo = app_in(PermissionMode::Manual);
    type_text(&mut yolo, "/mode yolo");
    yolo.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(yolo.mode, PermissionMode::Manual, "not before the user agrees");
    yolo.on_event(&Event::ApprovalRequested {
        request: RequestId::from("r1"),
        call: None,
        action: "switch to yolo mode".into(),
        reason: "yolo: no prompts".into(),
    });
    let ops = press(&mut yolo, KeyCode::Char('y'));
    assert!(matches!(&ops[0], Op::Approval { decision: ApprovalDecision::AllowOnce, .. }));
    assert_eq!(yolo.mode, PermissionMode::Manual, "the bar does not parse the question");
    yolo.on_event(&Event::ModeChanged { mode: PermissionMode::Yolo });
    assert_eq!(yolo.mode, PermissionMode::Yolo);

    let mut denied = app_in(PermissionMode::Manual);
    denied.on_event(&Event::ApprovalRequested {
        request: RequestId::from("r2"),
        call: None,
        action: "switch to yolo mode".into(),
        reason: "x".into(),
    });
    press(&mut denied, KeyCode::Char('n'));
    assert_eq!(denied.mode, PermissionMode::Manual);
}

fn app_in(mode: PermissionMode) -> App {
    let mut app = App::new(&ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    });
    app.on_event(&started("p", None, mode));
    app
}

// ---- transcript ----

#[test]
fn menus_and_the_command_list_add_nothing_to_the_transcript() {
    let mut b = Builder::new(OutputStyle::Efficient);
    assert!(b.push(&plan(2, "do things")).is_empty());
    for ev in [
        Event::CommandList { commands: vec![] },
        config_menu(None, "0.6"),
        Event::MenuClosed { menu: "config".into() },
    ] {
        assert!(b.push(&ev).is_empty(), "{ev:?}");
    }
    // the plan line is still pending: the gate that follows completes it
    let lines = b.push(&gate(teff_core::protocol::GateVerdict::Yes, 0.9));
    assert_eq!(texts(&lines), ["plan  2 tasks  gate yes 0.90"]);
}

#[test]
fn the_view_height_grows_for_a_menu_and_returns_after() {
    let mut app = app();
    let before = view::height(&app, 80, 24, Instant::now());
    app.on_event(&config_menu(None, "0.6"));
    let during = view::height(&app, 80, 24, Instant::now());
    assert!(during > before + 5, "{before} -> {during}");
    app.on_event(&Event::MenuClosed { menu: "config".into() });
    assert_eq!(view::height(&app, 80, 24, Instant::now()), before);
}

// ---- against the real engine ----

#[tokio::test(flavor = "current_thread")]
async fn the_tui_runs_a_menu_against_the_real_engine() {
    use crossterm::event::Event as CtEvent;
    use std::time::Duration;
    use teff_core::testing::{ScriptedProvider, engine_pair};
    use tokio::sync::mpsc;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let (front, handle) = engine_pair(&root, ScriptedProvider::new(vec![]));
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(80, 30)).unwrap();
    let info = ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    };
    let typist = tokio::spawn(async move {
        let send = |code: KeyCode| {
            let _ = keys_tx.send(CtEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        let pause = || tokio::time::sleep(Duration::from_millis(400));
        pause().await;
        for c in "/output-style".chars() {
            send(KeyCode::Char(c));
        }
        send(KeyCode::Enter);
        pause().await;
        send(KeyCode::Down);
        send(KeyCode::Enter);
        pause().await;
        for c in "/quit".chars() {
            send(KeyCode::Char(c));
        }
        send(KeyCode::Enter);
        keys_tx
    });
    tokio::time::timeout(
        Duration::from_secs(30),
        crate::tui::drive(&mut screen, front, info, keys),
    )
    .await
    .expect("the shell finished")
    .unwrap();
    handle.wait().await.expect("the session ended cleanly");
    drop(typist.await);
    // the inserted history (scrollback, then the screen): the `/` list grows the viewport to
    // the room it has, so how much of the history is still on screen depends on the command count
    let backend = screen.backend();
    let scrollback = backend.scrollback();
    let mut rows: Vec<String> = scrollback
        .content
        .chunks(usize::from(scrollback.area.width.max(1)))
        .map(|r| r.iter().map(|c| c.symbol()).collect::<String>().trim_end().to_owned())
        .collect();
    rows.extend(screen_rows(&backend));
    assert!(rows.iter().any(|r| r == "› /output-style"), "{rows:?}");
    assert!(rows.iter().any(|r| r == "output style  descriptive"), "{rows:?}");
}

// ---- column widths ----

fn menu_text(app: &App, width: usize) -> Vec<String> {
    menu_text_rows(app, width, usize::from(crate::tui::menu::MAX_MENU))
}

fn menu_text_rows(app: &App, width: usize, rows: usize) -> Vec<String> {
    app.menu
        .as_ref()
        .expect("a menu")
        .lines(width, rows)
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect()
}

#[test]
fn a_long_value_is_clipped_and_the_source_column_stays_visible() {
    let long = "v".repeat(300);
    let mut app = app();
    app.on_event(&config_menu(None, &long));
    let rows = menu_text(&app, 80);
    for r in &rows {
        assert!(r.chars().count() <= 80, "{} columns: {r}", r.chars().count());
    }
    let at = rows.iter().position(|r| r == "Config").unwrap();
    assert!(rows[at + 1].ends_with("source"), "{:?}", rows[at + 1]);
    assert!(rows[at + 2].contains('…'), "the long value is cut: {:?}", rows[at + 2]);
    assert!(rows[at + 2].ends_with("default"), "{:?}", rows[at + 2]);
    assert!(rows[at + 4].ends_with("global"), "{:?}", rows[at + 4]);
    // the first column keeps its natural width
    assert!(rows[at + 2].starts_with(" context.compact_at  "), "{:?}", rows[at + 2]);
}

#[test]
fn widths_come_from_the_rows_on_screen_not_from_every_row() {
    let mut rows: Vec<MenuRow> = (0..40).map(|i| row(&format!("k{i}"), &[&format!("k{i}"), "v", "src"])).collect();
    rows.push(row("far", &["far.away.key.that.is.long", &"w".repeat(200), "src"]));
    let mut app = app();
    app.on_event(&Event::Menu {
        menu: "long".into(),
        title: "Long".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows,
        keys: vec![plain_key("esc", "close")],
        footer: None,
        selected: None,
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    let shown = menu_text(&app, 80);
    let at = shown.iter().position(|r| r == "Long").unwrap();
    // the 200-character row is off screen, so it does not widen anything
    assert_eq!(shown[at + 2], " k0   v      src", "{:?}", shown[at + 2]);
}

#[test]
fn clipping_never_splits_a_wide_character() {
    let mut app = app();
    app.on_event(&config_menu(None, &"漢".repeat(100)));
    for r in menu_text(&app, 60) {
        assert!(unicode_width::UnicodeWidthStr::width(r.as_str()) <= 60, "{r}");
    }
}

#[test]
fn choosing_new_from_the_session_menu_starts_a_fresh_screen() {
    use teff_core::protocol::{CommandInfo, CommandKind};
    let commands = vec![
        CommandInfo { hidden: true, ..CommandInfo::new("session", "Start, resume or end a session") },
        CommandInfo {
            kind: CommandKind::Child,
            parent: Some("session".into()),
            ..CommandInfo::new("new", "Start a fresh session")
        },
        CommandInfo {
            kind: CommandKind::Child,
            parent: Some("session".into()),
            ..CommandInfo::new("resume", "Pick up an earlier session")
        },
    ];
    let mut app = app();
    app.on_event(&Event::CommandList { commands });
    app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(!app.take_fresh_screen());
    app.on_event(&Event::Menu {
        menu: "session".into(),
        title: "Session".into(),
        columns: vec!["command".into(), "what".into()],
        rows: vec![row("new", &["/session new", "Start a fresh session"]), row("resume", &["/session resume", "x"])],
        keys: vec![plain_key("enter", "run"), plain_key("esc", "close")],
        footer: None,
        selected: Some("new".into()),
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    let ops = press(&mut app, KeyCode::Enter);
    assert!(matches!(&ops[..], [Op::MenuAction { menu, row, .. }] if menu == "session" && row.as_deref() == Some("new")));
    // the engine starts the new session
    app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(app.take_fresh_screen(), "the old transcript is cleared like `/session new`");

    // another row of the menu keeps the screen
    app.on_event(&Event::Menu {
        menu: "session".into(),
        title: "Session".into(),
        columns: vec!["command".into(), "what".into()],
        rows: vec![row("new", &["/session new", "x"]), row("resume", &["/session resume", "x"])],
        keys: vec![plain_key("enter", "run"), plain_key("esc", "close")],
        footer: None,
        selected: Some("resume".into()),
        search: None, empty: None, tabs: vec![], tab: 0,
    });
    press(&mut app, KeyCode::Enter);
    app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(!app.take_fresh_screen());
}
