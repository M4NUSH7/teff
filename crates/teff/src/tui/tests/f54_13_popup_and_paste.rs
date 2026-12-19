//! Frozen tests of unit 54-13: nothing of the conversation reaches into a menu, and a large paste.

use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect, Size};
use ratatui::text::Line as RLine;
use teff_core::protocol::{ContextCategory, ContextReport, ContextRow, Event, Op, PermissionMode, channel};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use super::h43::H43;
use super::vt::info;
use super::{app, key, plain_key, row, started, started_with};
use crate::tui::activity::ActivityState;
use crate::tui::app::App;
use crate::tui::block::FooterState;
use crate::tui::frame::{self, FrameParts};
use crate::tui::full::drive_full;
use crate::tui::term::SYNC_BEGIN;
use crate::tui::theme::Token;
use crate::tui::{palette, prompt_box};

fn full_app() -> App {
    let mut a = app();
    a.full = true;
    a
}

fn menu_app() -> App {
    let mut a = full_app();
    a.on_event(&Event::Menu {
        menu: "model".into(),
        title: "Models".into(),
        columns: vec!["model".into(), "window".into()],
        rows: (0..30).map(|i| row(&format!("m{i}"), &[&format!("acme/model-{i:02}"), "128k"])).collect(),
        keys: vec![plain_key("enter", "use"), plain_key("esc", "close")],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    });
    a
}

/// 200 rows of two-column characters, every other one shifted a column, so that some straddle any edge.
fn conversation() -> Vec<RLine<'static>> {
    (0..200).map(|i| RLine::from(format!("{}{}", if i % 2 == 0 { "" } else { "a" }, "\u{5b57}".repeat(70)))).collect()
}

fn draw(terminal: &mut Terminal<TestBackend>, a: &App, tail: Vec<RLine<'static>>) -> Buffer {
    let parts = FrameParts {
        tail,
        following: true,
        scrolled: false,
        below: 0,
        home: false,
        activity: ActivityState::default(),
        footer: FooterState::Keys,
    };
    terminal.draw(|f| frame::draw(f, a, &parts, Instant::now())).unwrap();
    terminal.backend().buffer().clone()
}

fn fresh(w: u16, h: u16, a: &App, tail: Vec<RLine<'static>>) -> Buffer {
    draw(&mut Terminal::new(TestBackend::new(w, h)).unwrap(), a, tail)
}

/// The cells the panel of the menu covers.
fn panel_of(buf: &Buffer) -> Rect {
    let ground = palette::surface(Token::Panel).expect("a panel colour");
    let mut found: Option<Rect> = None;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if buf[(x, y)].bg == ground {
                let cell = Rect::new(x, y, 1, 1);
                found = Some(found.map_or(cell, |r| r.union(cell)));
            }
        }
    }
    found.expect("a panel")
}

/// The panel is whole and everything around it is the conversation.
fn assert_clean(screen: &Buffer, step: &str) {
    let (w, h) = (screen.area.width, screen.area.height);
    let menu = fresh(w, h, &menu_app(), Vec::new());
    let behind = fresh(w, h, &full_app(), conversation());
    let whole = fresh(w, h, &menu_app(), conversation());
    let panel = panel_of(&menu);
    let mut straddled = 0;
    for y in 0..h {
        for x in 0..w {
            let got = &screen[(x, y)];
            if panel.contains(Position::new(x, y)) {
                let want = &menu[(x, y)];
                assert_eq!((got.symbol(), got.bg), (want.symbol(), want.bg), "{step}: {w}x{h} panel cell {x},{y}");
                continue;
            }
            // a character the panel's edge cuts in two is left blank
            let cut = x + 1 == panel.x && y >= panel.y && y < panel.bottom() && behind[(x, y)].symbol().width() == 2;
            straddled += usize::from(cut);
            let want = if cut { " " } else { whole[(x, y)].symbol() };
            assert_eq!(got.symbol(), want, "{step}: {w}x{h} cell {x},{y} beside the panel {panel:?}");
        }
    }
    assert!(straddled > 0, "{step}: the fixture puts a wide character across the panel's edge");
}

#[test]
fn no_fragment_around_a_menu() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    draw(&mut terminal, &full_app(), conversation());
    let screen = draw(&mut terminal, &menu_app(), conversation());
    assert_clean(&screen, "opened");
}

#[test]
fn a_resize_with_a_menu_open() {
    let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
    draw(&mut terminal, &full_app(), conversation());
    draw(&mut terminal, &menu_app(), conversation());
    for (w, h) in [(80, 24), (120, 36)] {
        terminal.backend_mut().resize(w, h);
        let screen = draw(&mut terminal, &menu_app(), conversation());
        assert_clean(&screen, "resized");
    }
}

#[test]
fn closing_restores_the_conversation() {
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    draw(&mut terminal, &full_app(), conversation());
    draw(&mut terminal, &menu_app(), conversation());
    let screen = draw(&mut terminal, &full_app(), conversation());
    let want = fresh(80, 24, &full_app(), conversation());
    for y in 0..24 {
        for x in 0..80 {
            // the second column of a wide character is painted by the character itself
            if x > 0 && want[(x - 1, y)].symbol().width() == 2 {
                continue;
            }
            assert_eq!(screen[(x, y)].symbol(), want[(x, y)].symbol(), "cell {x},{y}");
            assert_eq!(screen[(x, y)].bg, want[(x, y)].bg, "ground of cell {x},{y}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_large_paste_is_one_edit() {
    // a terminal without bracketed paste delivers a paste as one key for each character, all at once
    let text = vec!["p".repeat(99); 30].join("\n");
    let (front, mut engine) = channel(64);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut h = H43::new(80, 24);
    engine.events.send(started("shop-api", Some("main"), PermissionMode::Manual)).await.unwrap();
    for c in text.chars() {
        let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
        keys_tx.send(CtEvent::Key(key(code))).unwrap();
    }
    drop(keys_tx);
    let drive = drive_full(&mut h.screen, front, info(), keys, None, Vec::new());
    tokio::time::timeout(Duration::from_secs(60), drive).await.expect("the loop ended").unwrap();

    while let Ok(op) = engine.ops.try_recv() {
        assert!(!matches!(op, Op::UserPrompt { .. }), "a line of the paste was sent: {op:?}");
    }
    let stream = h.vt.stream();
    let frames = stream.windows(SYNC_BEGIN.len()).filter(|w| *w == SYNC_BEGIN).count();
    assert!(frames <= 10, "{frames} frames for one paste of {} characters", text.len());
    let rows = h.rows();
    assert!(rows.iter().any(|r| r.contains("[pasted 2,999 characters, 30 lines]")), "{rows:#?}");
}

#[test]
fn pasted_text_wraps_at_words() {
    let words: Vec<String> = (0..40).map(|i| format!("alphabet{i:02}")).collect();
    let mut a = app();
    a.set_width(80);
    a.on_paste(&words.join(" "));
    let height = prompt_box::height(&a, 80, 24);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| prompt_box::draw(f, Rect::new(0, 0, 80, height), &a, Instant::now())).unwrap();
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..height).map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect()).collect();
    let text: Vec<&String> = rows.iter().filter(|r| words.iter().any(|w| r.contains(w.as_str()))).collect();
    assert!(text.len() >= 3, "the paste takes several rows: {rows:#?}");
    for line in text {
        // the first token of a row is the bar of the box
        for token in line.split_whitespace().skip(1) {
            assert!(words.iter().any(|w| w == token), "{token:?} is a part of a word: {rows:#?}");
        }
    }
}

/// 412 lines, 20,000 characters.
fn long_text() -> String {
    let lines: Vec<String> = (0..412)
        .map(|i| {
            let width = if i < 225 { 48 } else { 47 };
            let head = format!("line {i:03} ");
            format!("{head:x<width$}")
        })
        .collect();
    let text = lines.join("\n");
    assert_eq!(text.len(), 20_000);
    text
}

fn full_screen() -> H43 {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started_with(Some("acme/tiny"), None));
    h
}

fn paste(h: &mut H43, text: &str) {
    h.state.paste(&mut h.app, text, Size::new(80, 24), Instant::now());
}

fn drawn(h: &mut H43) -> Vec<String> {
    h.draw();
    h.rows()
}

#[test]
fn a_long_paste_is_a_chip() {
    const CHIP: &str = "[pasted 20,000 characters, 412 lines]";
    let text = long_text();
    let mut h = full_screen();
    paste(&mut h, &text);
    let rows = drawn(&mut h);
    assert!(rows.iter().any(|r| r.contains(CHIP)), "the chip: {rows:#?}");
    assert!(!rows.iter().any(|r| r.contains("line 4")), "not the raw text: {rows:#?}");

    h.key(key(KeyCode::Backspace));
    let rows = drawn(&mut h);
    assert!(!rows.iter().any(|r| r.contains("[pasted")), "backspace removes the chip: {rows:#?}");
    assert!(h.key(key(KeyCode::Enter)).is_empty(), "nothing is left to send");

    paste(&mut h, &text);
    h.key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
    let rows = drawn(&mut h);
    assert!(rows.iter().any(|r| r.contains("line 000")), "ctrl+o opens the reader with the text: {rows:#?}");
    h.key(key(KeyCode::Esc));
    let ops = h.key(key(KeyCode::Enter));
    assert_eq!(ops, [Op::UserPrompt { images: Vec::new(), text }], "sent whole");
}

#[test]
fn too_long_to_send() {
    let mut h = full_screen();
    h.event(&Event::ContextReport {
        report: ContextReport {
            model: "acme/tiny".into(),
            window: 64_000,
            used: 16_000,
            rows: vec![ContextRow { category: ContextCategory::System, tokens: 16_000, note: None }],
            cached_prefix: 0,
            prefix: 16_000,
            compact_at: 0.8,
        },
    });
    paste(&mut h, &"word ".repeat(60_000));
    let ops = h.key(key(KeyCode::Enter));
    assert!(ops.is_empty(), "nothing is sent");
    assert!(!h.app.input.is_empty(), "the message stays in the prompt");
    let said = h.state.store.plain(200).join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    for part in ["This message is too long for", "about 60k tokens", "the window has room for 48k", "shorten it, or /model"] {
        assert!(said.contains(part), "{part:?}: {said:?}");
    }
}
