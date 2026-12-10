//! ADR 0008 A: resize, unpadded scrollback, the agent message shade, the working indicator, the
//! orb, the phrases, sections, clearing on start and on a fresh session.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::Event as CtEvent;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
use teff_core::protocol::{
    ActivityPhase, CommandInfo, Event, OutputStyle, PermissionMode, TextKind, channel,
};
use tokio::sync::mpsc;

use super::*;
use crate::transcript::{Builder, Line, LineKind, Span, Style, section_line};
use crate::tui::app::{AGENT_GUTTER, App};
use crate::tui::theme::{self, Depth, Token};
use crate::tui::welcome::Welcome;
use crate::tui::{Screen, ShellInfo, drive_with, orb, palette, phrases, view};

fn info() -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    }
}

fn rgb(token: Token) -> ratatui::style::Color {
    let (r, g, b) = theme::rgb(token);
    ratatui::style::Color::Rgb(r, g, b)
}

fn is_blank(c: &Cell) -> bool {
    c.symbol() == " "
        && c.fg == ratatui::style::Color::Reset
        && c.bg == ratatui::style::Color::Reset
        && c.modifier.is_empty()
}

/// Resizes a test backend the way a terminal with reflow does: each row's content (up to its
/// last cell that is not a default blank, so a coloured space counts) re-wraps at the new
/// width, the cursor moves with its row, and rows that no longer fit leave at the top.
fn reflow(backend: &mut TestBackend, width: u16, height: u16) {
    let old = backend.buffer().clone();
    let w = usize::from(old.area.width);
    let cursor = backend.get_cursor_position().unwrap();
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut cursor_row = 0;
    for (y, row) in old.content.chunks(w).enumerate() {
        if y == usize::from(cursor.y) {
            cursor_row = rows.len();
        }
        let end = row.iter().rposition(|c| !is_blank(c)).map_or(0, |i| i + 1);
        if end == 0 {
            rows.push(Vec::new());
            continue;
        }
        for chunk in row[..end].chunks(usize::from(width)) {
            rows.push(chunk.to_vec());
        }
    }
    let height_us = usize::from(height);
    while rows.len() > height_us && rows.len() > cursor_row + 1 && rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    let drop = rows.len().saturating_sub(height_us).min(cursor_row);
    rows.drain(..drop);
    backend.resize(width, height);
    let mut cells = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let c = rows
                .get(usize::from(y))
                .and_then(|r| r.get(usize::from(x)))
                .cloned()
                .unwrap_or(Cell::EMPTY);
            cells.push((x, y, c));
        }
    }
    backend.draw(cells.iter().map(|(x, y, c)| (*x, *y, c))).unwrap();
    let y = (cursor_row - drop).min(height_us - 1) as u16;
    backend.set_cursor_position(Position::new(0, y)).unwrap();
}

fn frames(backend: &TestBackend) -> usize {
    screen_rows(backend)
        .iter()
        .filter(|r| r.starts_with('\u{256d}'))
        .count()
}

/// A screen with a committed agent message and a diff, ready to be resized.
fn busy_screen(width: u16, height: u16) -> (Screen<TestBackend>, App) {
    let mut app = App::new(&info());
    app.set_width(width);
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(TestBackend::new(width, height)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let mut lines = app.submit("change it".into()).lines;
    lines.extend(app.on_event(&turn_started()));
    lines.extend(app.on_event(&text(TextKind::Finding, "Changed the greeting in the file.", true)));
    lines.extend(app.on_event(&Event::Diff {
        path: "src/a.txt".into(),
        old: "hello\nworld\n".into(),
        new: "hello\nthere\n".into(),
    }));
    lines.extend(app.on_event(&turn_ended()));
    lines.extend(app.commit_diff());
    screen.insert(&lines).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    (screen, app)
}

/// No committed row carries a background past its text.
fn assert_no_trailing_background(backend: &TestBackend) {
    let buf = backend.buffer();
    let w = usize::from(buf.area.width);
    for (y, row) in buf.content.chunks(w).enumerate() {
        let end = row.iter().rposition(|c| c.symbol() != " ").map_or(0, |i| i + 1);
        for (x, c) in row.iter().enumerate().skip(end) {
            assert_eq!(c.bg, ratatui::style::Color::Reset, "background at {x},{y}");
        }
    }
}

#[test]
fn resizes_leave_exactly_one_input_frame() {
    let (mut screen, app) = busy_screen(80, 24);
    assert_eq!(frames(&screen.backend()), 1);
    let mut shrunk = false;
    for (w, h) in [(120, 30), (60, 24), (80, 24), (200, 50), (60, 15), (80, 24)] {
        // this test terminal does not bring rows back from its scrollback when it grows
        shrunk |= h < 24;
        reflow(&mut screen.backend_mut(), w, h);
        screen.draw(&app, Instant::now()).unwrap();
        let backend = screen.backend();
        assert_eq!(frames(&backend), 1, "{w}x{h}: {:#?}", screen_rows(&backend));
        let rows = screen_rows(&backend);
        let top = rows.iter().position(|r| r.starts_with('\u{256d}')).unwrap();
        assert_eq!(rows[top].chars().count(), usize::from(w), "the frame spans the new width");
        assert!(rows[top + 3].starts_with(" \u{25cf} manual"), "{rows:?}");
        assert_eq!(top, rows.len() - 4, "{w}x{h}: the input frame is on the last rows");
        if h >= 24 && w >= 80 && !shrunk {
            // the transcript above the viewport survives (a short terminal scrolls it away)
            assert!(
                rows.iter().any(|r| r.ends_with("Changed the greeting in the file.")),
                "{w}x{h}: {rows:?}"
            );
        }
    }
}

#[test]
fn committed_diff_and_agent_rows_have_no_trailing_background() {
    let (mut screen, app) = busy_screen(80, 24);
    assert_no_trailing_background(&screen.backend());
    let rows = screen_rows(&screen.backend());
    assert!(rows.iter().any(|r| r == "2 - world"), "{rows:?}");
    // narrowing reflows nothing into stray background rows
    reflow(&mut screen.backend_mut(), 60, 24);
    screen.draw(&app, Instant::now()).unwrap();
    assert_no_trailing_background(&screen.backend());
}

/// A backend that records which cells were written.
struct Rec {
    inner: TestBackend,
    written: Vec<(u16, u16)>,
}

impl Backend for Rec {
    type Error = <TestBackend as Backend>::Error;
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<(u16, u16, &Cell)> = content.collect();
        self.written.extend(cells.iter().map(|(x, y, _)| (*x, *y)));
        self.inner.draw(cells.into_iter())
    }
    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.inner.append_lines(n)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.inner.get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> Result<(), Self::Error> {
        self.inner.set_cursor_position(p)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.inner.clear()
    }
    fn clear_region(&mut self, t: ClearType) -> Result<(), Self::Error> {
        self.inner.clear_region(t)
    }
    fn size(&self) -> Result<Size, Self::Error> {
        self.inner.size()
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.inner.window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.inner.flush()
    }
}

#[test]
fn an_inserted_line_writes_its_text_and_not_its_blank_tail() {
    let rec = Rec {
        inner: TestBackend::new(60, 15),
        written: Vec::new(),
    };
    let mut screen = Screen::new(rec).unwrap();
    screen.backend_mut().written.clear();
    // the first row pushed to the scrollback is `short`; eleven more fill the stream area
    let mut lines = vec![Line::new(LineKind::Status, vec![Span::plain("short   ")])];
    lines.extend((0..11).map(|i| Line::new(LineKind::Status, vec![Span::plain(format!("fill {i}"))])));
    screen.insert(&lines).unwrap();
    let written: HashSet<(u16, u16)> = screen.backend().written.iter().copied().collect();
    let row0: Vec<u16> = (0..60).filter(|x| written.contains(&(*x, 0))).collect();
    assert_eq!(row0, (0..5).collect::<Vec<_>>(), "only `short` is written");
}

#[test]
fn agent_message_text_sits_on_its_shade_and_the_gutter_does_not() {
    let mut app = App::new(&info());
    app.on_event(&turn_started());
    let lines = app.on_event(&text(TextKind::Finding, "First line.\n\nSecond one.", true));
    let first = lines.iter().find(|l| l.agent.is_some()).unwrap();
    assert_eq!(first.spans[0].style, Style::Agent, "the orb leads the block");
    assert_eq!(first.agent, Some(AGENT_GUTTER));
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.insert(&lines).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend);
    let at = rows.iter().position(|r| r.ends_with("First line.")).unwrap() as u16;
    let buf = backend.buffer();
    for x in 0..AGENT_GUTTER as u16 {
        assert_eq!(buf[(x, at)].bg, ratatui::style::Color::Reset, "gutter {x}");
    }
    for x in AGENT_GUTTER as u16..AGENT_GUTTER as u16 + 11 {
        assert_eq!(buf[(x, at)].bg, rgb(Token::MsgAgentBg), "text {x}");
    }
    assert_eq!(buf[(AGENT_GUTTER as u16 + 11, at)].bg, ratatui::style::Color::Reset);
    // the blank line between paragraphs has no shade at all
    for x in 0..60 {
        assert_eq!(buf[(x, at + 1)].bg, ratatui::style::Color::Reset);
    }
    let second = rows.iter().position(|r| r == "   Second one.").expect("the gutter indents");
    assert_eq!(buf[(3, second as u16)].bg, rgb(Token::MsgAgentBg));
    // depths: computed fallbacks, none without colour
    assert!(matches!(palette::agent_bg_at(Depth::Ansi256), Some(ratatui::style::Color::Indexed(_))));
    assert!(palette::agent_bg_at(Depth::Ansi16).is_some());
    assert_eq!(palette::agent_bg_at(Depth::None), None);
}

#[test]
fn command_output_outside_a_turn_is_not_an_agent_message() {
    let mut app = App::new(&info());
    let lines = app.on_event(&text(TextKind::Finding, "/help output", true));
    assert_eq!(texts(&lines), ["/help output"]);
    assert!(lines.iter().all(|l| l.agent.is_none()));
}

#[test]
fn a_blank_line_separates_turns() {
    let mut app = App::new(&info());
    let mut all = app.submit("one".into()).lines;
    all.extend(app.on_event(&turn_started()));
    all.extend(app.on_event(&tool("c1", teff_core::protocol::Role::Orchestrator, None, "read", "a.rs")));
    all.extend(app.on_event(&finished("c1", teff_core::protocol::ToolStatus::Ok, None)));
    all.extend(app.on_event(&text(TextKind::Finding, "Done.", true)));
    all.extend(app.on_event(&turn_ended()));
    all.extend(app.submit("two".into()).lines);
    let t = texts(&all);
    let orb: String = orb::still().iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        t,
        [
            "› one".to_owned(),
            String::new(),
            "● Read(a.rs)".to_owned(),
            String::new(),
            format!("{orb} Done."),
            String::new(),
            "› two".to_owned(),
            String::new(),
        ]
    );
}

#[test]
fn the_indicator_follows_the_phase_and_goes_at_the_end_of_the_turn() {
    let mut app = App::new(&info());
    assert!(view::indicator(&app, 100, Instant::now()).is_none(), "idle: no line");
    app.on_event(&turn_started());
    let line = |app: &App, at: Instant| -> String {
        view::indicator(app, 120, at)
            .unwrap()
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    };
    let start = app.turn.as_ref().unwrap().since;
    let first = line(&app, start);
    assert!(first.contains(" thinking \u{b7} "), "{first:?}");
    assert!(first.contains(" \u{b7} 0s \u{b7} \u{2193} 0 tokens"), "{first:?}");
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Reading,
        detail: Some("src/a.rs".into()),
    });
    let spans = view::indicator(&app, 120, start).unwrap();
    let phase = spans.iter().find(|s| s.text == "reading").expect("the keyword");
    assert_eq!(phase.style, Style::Phase);
    assert!(spans.iter().any(|s| s.text == " src/a.rs" && s.style == Style::Dim));
    // the phrase rotates every 3 s; time and tokens follow
    app.on_event(&text(TextKind::Finding, &"x".repeat(400), false));
    let later = line(&app, start + Duration::from_secs(4));
    assert!(later.contains(" \u{b7} 4s \u{b7} \u{2193} 100 tokens"), "{later:?}");
    let seed = app.turn.as_ref().unwrap().seed;
    assert!(first.contains(phrases::at(seed, Duration::ZERO)));
    assert!(later.contains(phrases::at(seed, Duration::from_secs(4))));
    assert_ne!(phrases::at(seed, Duration::ZERO), phrases::at(seed, Duration::from_secs(4)));
    // the orb moves while the turn runs
    let orb_at = |t: u64| -> String {
        view::indicator(&app, 120, start + Duration::from_millis(t)).unwrap()[1..3]
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    };
    assert_ne!(orb_at(0), orb_at(600));
    // idle hides it; a later phase brings it back; the turn's end removes it
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Idle,
        detail: None,
    });
    assert!(view::indicator(&app, 120, start).is_none());
    app.on_event(&Event::Activity {
        phase: ActivityPhase::Editing,
        detail: Some("b.rs".into()),
    });
    assert!(line(&app, Instant::now()).contains("editing b.rs"));
    app.on_event(&turn_ended());
    assert!(view::indicator(&app, 120, Instant::now()).is_none());
}

#[test]
fn the_indicator_sits_above_the_input_and_redraws_only_while_a_turn_runs() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let now = Instant::now();
    assert!(!app.tick(now), "idle: nothing to redraw");
    let idle_h = view::height(&app, 80, 24, now);
    app.on_event(&turn_started());
    assert!(app.tick(now), "a running turn redraws every tick");
    assert_eq!(view::height(&app, 80, 24, now), idle_h + 1);
    let mut screen = Screen::new(TestBackend::new(80, 15)).unwrap();
    screen.draw(&app, now).unwrap();
    let rows = screen_rows(&screen.backend());
    let frame = rows.iter().position(|r| r.starts_with('\u{256d}')).unwrap();
    assert!(rows[frame - 1].contains("thinking"), "{rows:?}");
    app.on_event(&turn_ended());
    assert!(!app.tick(now));
}

#[test]
fn the_orb_lights_its_rings_from_the_centre_out() {
    let cycle = orb::CYCLE.as_millis() as u64;
    let at = |ms: u64| orb::lit_at(Duration::from_millis(ms));
    assert_eq!(at(0), [true, false, false], "the centre first");
    assert_eq!(at(cycle / 4), [true, true, false]);
    assert_eq!(at(cycle / 2), [false, true, true]);
    assert_eq!(at(cycle * 3 / 4), [false, false, true], "then the corners");
    assert_eq!(at(cycle), at(0), "one wave per cycle");
    for ms in (0..cycle).step_by(100) {
        let frame = orb::frame(Duration::from_millis(ms), Depth::TrueColor);
        assert_eq!(frame.len(), 2);
        for cell in &frame {
            let c = cell.text.chars().next().unwrap();
            assert!(('\u{2800}'..='\u{28ff}').contains(&c), "braille: {c:?}");
            assert!(matches!(cell.style, Style::Agent | Style::AgentBright));
        }
    }
    // a lit centre is the bright cell
    assert_eq!(orb::frame(Duration::ZERO, Depth::TrueColor)[1].style, Style::AgentBright);
    // without colour, and idle, it holds still
    for ms in [0, 300, 700] {
        assert_eq!(orb::frame(Duration::from_millis(ms), Depth::None), orb::still());
    }
    let still: String = orb::still().iter().map(|s| s.text.as_str()).collect();
    assert_eq!(still, "\u{2810}\u{2817}");
}

#[test]
fn there_are_enough_distinct_phrases_and_a_turn_walks_them_all() {
    assert!(phrases::PHRASES.len() >= 40);
    let distinct: HashSet<&str> = phrases::PHRASES.iter().copied().collect();
    assert_eq!(distinct.len(), phrases::PHRASES.len());
    for p in phrases::PHRASES {
        let first = p.split(' ').next().unwrap();
        assert!(first.ends_with("ing"), "a gerund: {p}");
    }
    let walked: HashSet<&str> = (0..phrases::PHRASES.len() as u64)
        .map(|i| phrases::at(5, phrases::EVERY * i as u32))
        .collect();
    assert_eq!(walked.len(), phrases::PHRASES.len());
    assert_eq!(phrases::at(5, Duration::from_millis(2999)), phrases::at(5, Duration::ZERO));
}

#[test]
fn a_section_is_a_titled_rule_to_the_width() {
    let mut b = Builder::new(OutputStyle::Efficient);
    b.set_width(30);
    let lines = b.push(&text(TextKind::Section, "Session", true));
    assert_eq!(texts(&lines), [format!("\u{2500}\u{2500} Session {}", "\u{2500}".repeat(19))]);
    assert_eq!(lines[0].kind, LineKind::Section);
    assert_eq!(lines[0].spans[1].style, Style::Bold);
    assert_eq!(lines[0].spans[0].style, Style::Faint);
    assert_eq!(lines[0].spans[3].style, Style::Faint);
    assert_eq!(section_line("x", 4).text(), "\u{2500}\u{2500} x");
    // in the TUI it is not an agent message, even during a turn
    let mut app = App::new(&info());
    app.on_event(&turn_started());
    let lines = app.on_event(&text(TextKind::Section, "Stats", true));
    assert!(lines.iter().all(|l| l.agent.is_none()));
}

#[tokio::test(flavor = "current_thread")]
async fn the_printer_draws_a_section_in_plain_dashes_off_a_terminal() {
    let (front, mut engine) = channel(16);
    let play = async move {
        let _ = engine.ops.recv().await;
        for ev in [
            turn_started(),
            text(TextKind::Section, "Totals", true),
            text(TextKind::Finding, "x", true),
            turn_ended(),
        ] {
            engine.events.send(ev).await.unwrap();
        }
        while let Some(op) = engine.ops.recv().await {
            if op == teff_core::protocol::Op::Shutdown {
                engine.events.send(Event::SessionEnded).await.unwrap();
                break;
            }
        }
    };
    let mut out = Vec::new();
    let (code, ()) = tokio::join!(
        crate::headless::run_with(front, "go".into(), &mut out, OutputStyle::Efficient, false),
        play
    );
    assert_eq!(code, 0);
    let out = String::from_utf8(out).unwrap();
    let rule = out.lines().find(|l| l.contains("Totals")).expect("the section");
    assert!(rule.starts_with("-- Totals ---"), "{rule:?}");
    assert!(!rule.contains('\u{2500}'));
}

fn welcome() -> Welcome {
    Welcome {
        version: env!("CARGO_PKG_VERSION").into(),
        model: None,
        effort: None,
        cwd: "~/p".into(),
        git: None,
    }
}

#[tokio::test(flavor = "current_thread")]
async fn startup_scrolls_the_old_screen_into_the_scrollback_and_pins_the_welcome_box() {
    for clear in [true, false] {
        let mut backend = TestBackend::new(60, 24);
        let old: Vec<(u16, u16, Cell)> = (0..60)
            .map(|x| {
                let mut c = Cell::EMPTY;
                c.set_symbol("x");
                (x, 2, c)
            })
            .collect();
        backend.draw(old.iter().map(|(x, y, c)| (*x, *y, c))).unwrap();
        backend.set_cursor_position(Position::new(0, 5)).unwrap();
        let mut screen = Screen::new(backend).unwrap();
        let (front, engine) = channel(16);
        let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
        let events = engine.events;
        let play = async move {
            events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
            events.send(Event::SessionEnded).await.unwrap();
            drop(engine.ops);
        };
        let shell = ShellInfo {
            clear_on_start: clear,
            ..info()
        };
        let (result, ()) = tokio::join!(drive_with(&mut screen, front, shell, keys, Some(welcome())), play);
        result.unwrap();
        // the loop ended with the session: one draw shows what the stream holds
        screen.draw(&App::new(&info()), Instant::now()).unwrap();
        let backend = screen.backend();
        let rows = screen_rows(&backend);
        assert!(!rows.iter().any(|r| r.starts_with("xxxx")), "{clear}: the old rows left the screen: {rows:?}");
        let scrollback = scrollback_rows(&backend);
        assert_eq!(
            scrollback.iter().filter(|r| r.starts_with("xxxx")).count(),
            1,
            "{clear}: the old row is in the scrollback once: {scrollback:?}"
        );
        // the welcome box is the first block of the stream: row 1, nothing above it
        assert!(rows[0].starts_with('\u{256d}'), "{clear}: the welcome box starts on row 1: {rows:?}");
        assert!(rows[1].starts_with('\u{2502}'), "{clear}: {rows:?}");
        assert!(rows[rows.len() - 4].starts_with('\u{256d}'), "{clear}: the input box is on the last rows: {rows:?}");
    }
}

#[test]
fn new_and_clear_start_a_fresh_screen_with_a_fresh_welcome_box() {
    let commands = ["clear", "new", "model"]
        .iter()
        .map(|n| CommandInfo {
            name: (*n).into(),
            summary: String::new(),
            args: Vec::new(),
            ..CommandInfo::default()
        })
        .collect();
    for cmd in ["/new", "/clear", "/cle"] {
        let mut app = App::new(&info());
        app.set_welcome(Some(welcome()));
        app.on_event(&Event::CommandList { commands: Vec::clone(&commands) });
        let first = app.on_event(&started("p", None, PermissionMode::Manual));
        assert!(texts(&first).iter().any(|t| t.contains("Teff")));
        assert!(!app.take_fresh_screen());
        app.on_event(&usage(10, 0, 0.5, 0.4, "x/m"));
        app.submit(cmd.into());
        let second = app.on_event(&started("p", None, PermissionMode::Manual));
        assert!(app.take_fresh_screen(), "{cmd}");
        assert!(!app.take_fresh_screen(), "once");
        assert!(texts(&second).iter().any(|t| t.contains("Teff")), "{cmd}: a fresh welcome box");
        assert_eq!(app.builder.totals().cost_usd, 0.0, "the new session's usage starts at zero");
    }
    // a session switch for another reason (`/resume`) keeps the screen
    let mut app = App::new(&info());
    app.set_welcome(Some(welcome()));
    app.on_event(&Event::CommandList { commands });
    app.on_event(&started("p", None, PermissionMode::Manual));
    app.submit("/model".into());
    let again = app.on_event(&started("p", None, PermissionMode::Manual));
    assert!(!app.take_fresh_screen());
    assert!(!texts(&again).iter().any(|t| t.contains("Teff")));
}

#[test]
fn clear_screen_wipes_the_visible_rows_and_starts_at_the_top() {
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen
        .insert(&[Line::new(LineKind::Status, vec![Span::plain("old text")])])
        .unwrap();
    screen.clear_screen().unwrap();
    let app = App::new(&info());
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(!rows.iter().any(|r| r.contains("old text")), "{rows:?}");
    assert!(rows[rows.len() - 4].starts_with('\u{256d}'), "the input box is on the last rows: {rows:?}");
    assert!(rows[..rows.len() - 4].iter().all(String::is_empty), "{rows:?}");
}
