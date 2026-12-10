//! The full-height screen (ADR 0035, bug 45): the input pinned to the last rows, popups that
//! never scroll the terminal, resizes that leave one clean frame, and a scrollback that holds
//! every transcript row once and in order.

use std::convert::Infallible;
use std::io;
use std::time::Instant;

use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::layout::{Position, Size};
use teff_core::protocol::{AgentId, CommandInfo, Event, OutputStyle, PermissionMode, Role, TextKind, channel};
use crossterm::event::Event as CtEvent;
use tokio::sync::mpsc;

use super::*;
use crate::transcript::{Line, LineKind, Span};
use crate::tui::app::App;
use crate::tui::{Screen, ShellInfo, drive, view};

fn info() -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    }
}

/// A test backend that keeps the text of every row that scrolls off the top, whatever the width
/// is later resized to (the stock scrollback is one flat buffer that a width change garbles).
/// It also records every erase with the cursor where it happened and every cell written, and can
/// act as a terminal that never answers the cursor position query.
struct Scroll {
    inner: TestBackend,
    lines: Vec<String>,
    clears: Vec<(ClearType, Position)>,
    drawn: Vec<(u16, u16)>,
    no_cursor_read: bool,
}

impl Scroll {
    fn new(width: u16, height: u16) -> Self {
        Scroll {
            inner: TestBackend::new(width, height),
            lines: Vec::new(),
            clears: Vec::new(),
            drawn: Vec::new(),
            no_cursor_read: false,
        }
    }
}

fn ok<T>(r: Result<T, Infallible>) -> io::Result<T> {
    r.map_err(|e| match e {})
}

impl Backend for Scroll {
    type Error = io::Error;
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        let cells: Vec<_> = content.collect();
        self.drawn.extend(cells.iter().map(|(x, y, _)| (*x, *y)));
        ok(self.inner.draw(cells.into_iter()))
    }
    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        let at = ok(self.inner.get_cursor_position())?;
        let size = ok(self.inner.size())?;
        let below = size.height.saturating_sub(1).saturating_sub(at.y);
        if n > below {
            let by = usize::from(n - below);
            let mut rows = screen_rows(&self.inner);
            rows.resize(by.max(rows.len()), String::new());
            self.lines.extend(rows.into_iter().take(by));
        }
        ok(self.inner.append_lines(n))
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        ok(self.inner.hide_cursor())
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        ok(self.inner.show_cursor())
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        if self.no_cursor_read {
            return Err(io::Error::other("no cursor position report"));
        }
        ok(self.inner.get_cursor_position())
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> io::Result<()> {
        ok(self.inner.set_cursor_position(p))
    }
    fn clear(&mut self) -> io::Result<()> {
        let at = ok(self.inner.get_cursor_position())?;
        self.clears.push((ClearType::All, at));
        ok(self.inner.clear())
    }
    fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
        let at = ok(self.inner.get_cursor_position())?;
        self.clears.push((t, at));
        ok(self.inner.clear_region(t))
    }
    fn size(&self) -> io::Result<Size> {
        ok(self.inner.size())
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        ok(self.inner.window_size())
    }
    fn flush(&mut self) -> io::Result<()> {
        ok(self.inner.flush())
    }
}

fn input_box(width: usize) -> [String; 3] {
    [
        format!("╭{}╮", "─".repeat(width - 2)),
        format!("│ ›{}│", " ".repeat(width - 4)),
        format!("╰{}╯", "─".repeat(width - 2)),
    ]
}

fn status(text: impl Into<String>) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(text)])
}

fn numbered(from: usize, to: usize) -> Vec<Line> {
    (from..to).map(|i| status(format!("row {i:03}"))).collect()
}

fn expected(to: usize) -> Vec<String> {
    (0..to).map(|i| format!("row {i:03}")).collect()
}

/// The stream area of a screen (everything above the four chrome rows).
fn stream(rows: &[String]) -> &[String] {
    &rows[..rows.len() - 4]
}

/// The transcript rows (`row NNN`) in the scrollback, then on the screen.
fn transcript(scrolled: &[String], rows: &[String]) -> Vec<String> {
    scrolled
        .iter()
        .chain(stream(rows))
        .filter(|r| r.starts_with("row "))
        .cloned()
        .collect()
}

fn assert_pinned(rows: &[String], width: u16, label: &str) {
    let last = rows.len();
    assert_eq!(rows[last - 4..last - 1], input_box(usize::from(width)), "{label}: {rows:?}");
    assert!(rows[last - 1].starts_with(" ● manual"), "{label}: {rows:?}");
    let tops = rows.iter().filter(|r| r.starts_with('╭')).count();
    let bottoms = rows.iter().filter(|r| r.starts_with('╰')).count();
    assert_eq!((tops, bottoms), (1, 1), "{label}: no repeated border row: {rows:?}");
}

#[test]
fn the_input_box_is_on_the_last_rows_at_every_size() {
    for (w, h) in [(80, 24), (120, 40), (60, 15), (200, 60)] {
        let mut app = App::new(&info());
        app.on_event(&started("p", None, PermissionMode::Manual));
        let mut screen = Screen::new(TestBackend::new(w, h)).unwrap();
        screen.draw(&app, Instant::now()).unwrap();
        let rows = screen_rows(&screen.backend());
        assert_eq!(rows.len(), usize::from(h));
        assert_pinned(&rows, w, "empty transcript");
        assert!(stream(&rows).iter().all(String::is_empty), "{w}x{h}: a blank stream area: {rows:?}");
        // a long transcript fills the stream area; the input does not move
        screen.insert(&numbered(0, 150)).unwrap();
        screen.draw(&app, Instant::now()).unwrap();
        let rows = screen_rows(&screen.backend());
        assert_pinned(&rows, w, "long transcript");
        assert_eq!(rows[usize::from(h) - 5], "row 149", "{w}x{h}: the newest row sits right above the input");
        assert_eq!(screen.term.get_frame().area().height, h, "{w}x{h}: the viewport is as tall as the terminal");
    }
}

#[test]
fn opening_the_slash_list_changes_neither_the_viewport_nor_the_scrollback() {
    let commands = ["help", "clear", "model", "new"]
        .iter()
        .map(|n| CommandInfo {
            name: (*n).into(),
            summary: String::new(),
            args: Vec::new(),
            ..CommandInfo::default()
        })
        .collect();
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    app.on_event(&Event::CommandList { commands });
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    screen.insert(&numbered(0, 40)).unwrap();
    screen.draw(&app, now).unwrap();
    let before = screen_rows(&screen.backend().inner);
    let scrolled = screen.backend().lines.clone();
    assert!(!scrolled.is_empty(), "the transcript already overflowed");

    app.input.insert_str("/");
    screen.draw(&app, now).unwrap();
    let open = screen_rows(&screen.backend().inner);
    assert_eq!(screen.term.get_frame().area().height, 24, "the viewport keeps its height");
    assert_eq!(screen.backend().lines, scrolled, "nothing scrolled into the scrollback");
    assert!(open[20].starts_with('╭') && open[23].starts_with(" ● manual"), "the input stays on the last rows: {open:?}");
    assert!(open[..20].iter().any(|r| r.contains("/clear")), "the list opens above the input: {open:?}");

    app.input.clear();
    screen.draw(&app, now).unwrap();
    let closed = screen_rows(&screen.backend().inner);
    assert_eq!(screen.backend().lines, scrolled, "closing scrolls nothing either");
    assert_eq!(closed[..20], before[..20], "the rows the list hid are back");
}

#[test]
fn a_resize_sequence_leaves_one_input_frame_and_every_row_once() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    let mut sent = 0;
    for (w, h) in [(80, 24), (60, 20), (120, 40), (80, 24)] {
        if (w, h) != (80, 24) || sent > 0 {
            screen.backend_mut().inner.resize(w, h);
            screen.refresh().unwrap();
        }
        // live rows and finished rows arrive around the settle
        screen.insert(&numbered(sent, sent + 18)).unwrap();
        sent += 18;
        app.on_event(&text(TextKind::Finding, "a live line", false));
        screen.draw(&app, now).unwrap();
        let backend = screen.backend();
        let rows = screen_rows(&backend.inner);
        assert_eq!(rows.len(), usize::from(h));
        let label = format!("{w}x{h}");
        assert_pinned(&rows, w, &label);
        // the live line follows the last transcript row; the gap, if any, sits between it and the input
        let live = rows.iter().rposition(|r| r.contains("a live line")).unwrap();
        assert!(live < rows.len() - 4, "{label}: live rows sit above the input: {rows:?}");
        assert!(rows[live - 1].starts_with("row "), "{label}: live rows follow the last stream row: {rows:?}");
        assert!(rows[live + 1..rows.len() - 4].iter().all(String::is_empty), "{label}: {rows:?}");
        assert_eq!(transcript(&backend.lines, &rows), expected(sent), "{label}");
        drop(backend);
        // the live line ends: it joins the transcript
        let done = app.on_event(&text(TextKind::Finding, "", true));
        screen.insert(&done).unwrap();
        screen.draw(&app, now).unwrap();
    }
}

#[test]
fn the_screen_redraws_at_a_new_size_without_a_settle_step_too() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    screen.insert(&numbered(0, 60)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    for (w, h) in [(60, 15), (100, 30), (64, 18)] {
        screen.backend_mut().inner.resize(w, h);
        screen.draw(&app, Instant::now()).unwrap();
        let backend = screen.backend();
        let rows = screen_rows(&backend.inner);
        assert_pinned(&rows, w, &format!("{w}x{h}"));
        assert_eq!(transcript(&backend.lines, &rows), expected(60), "{w}x{h}");
    }
}

#[test]
fn overflow_rows_reach_the_scrollback_once_and_in_order() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(Scroll::new(60, 15)).unwrap();
    let mut sent = 0;
    // batches of different sizes, drawn or not between them
    for (i, n) in [1, 3, 7, 12, 2, 30, 5].into_iter().enumerate() {
        screen.insert(&numbered(sent, sent + n)).unwrap();
        sent += n;
        if i % 2 == 0 {
            screen.draw(&app, Instant::now()).unwrap();
        }
    }
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend.inner);
    assert_eq!(transcript(&backend.lines, &rows), expected(sent));
    assert_eq!(stream(&rows).iter().filter(|r| r.starts_with("row ")).count(), 11, "the stream area is full");
    assert!(rows[0].starts_with("row ") && rows[10].starts_with("row "), "from its first row to its last: {rows:?}");
    assert!(backend.lines.iter().all(|r| r.is_empty() || r.starts_with("row ")), "{:?}", backend.lines);
}

#[test]
fn a_wrapped_line_pushed_in_part_is_not_repeated_or_cut() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(Scroll::new(60, 15)).unwrap();
    // each line is five to 26 words: one to three rows at 60 columns, so the pushes cut through lines
    let mut next = 0;
    for i in 0..20 {
        let count = [5, 14, 26, 9][i % 4];
        let words: Vec<String> = (next..next + count).map(|n| format!("w{n:03}")).collect();
        next += count;
        screen.insert(&[status(words.join(" "))]).unwrap();
        screen.draw(&app, Instant::now()).unwrap();
    }
    let backend = screen.backend();
    let rows = screen_rows(&backend.inner);
    let words: Vec<String> = backend
        .lines
        .iter()
        .chain(stream(&rows))
        .flat_map(|r| r.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .collect();
    let all: Vec<String> = (0..next).map(|n| format!("w{n:03}")).collect();
    assert_eq!(words, all);
}

#[test]
fn a_terminal_shorter_than_the_chrome_degrades_without_a_panic() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    app.input.insert_str("typed");
    // below 15 rows (or 60 columns) only the notice is drawn: its first line alone under 4 rows
    for (w, h) in (1u16..=14).map(|h| (60u16, h)).chain([(59, 30), (40, 24)]) {
        let mut screen = Screen::new(TestBackend::new(w, h)).unwrap();
        screen.insert(&numbered(0, 30)).unwrap();
        screen.draw(&app, Instant::now()).unwrap();
        let rows = screen_rows(&screen.backend());
        assert_eq!(rows.len(), usize::from(h));
        assert_eq!(screen.term.get_frame().area().height, h, "{w}x{h}: the viewport is as tall as the terminal");
        let notice = format!("Terminal too small: {w}x{h}, needs 60x15");
        assert_eq!(rows[0], notice.chars().take(usize::from(w)).collect::<String>(), "{w}x{h}: {rows:?}");
        let quit = if h >= 4 { "Ctrl+C quits" } else { "" };
        assert_eq!(rows.get(1).map(String::as_str).unwrap_or(quit), quit, "{w}x{h}: {rows:?}");
        assert!(rows[2.min(rows.len())..].iter().all(String::is_empty), "{w}x{h}: nothing else is drawn: {rows:?}");
        assert!(rows.iter().all(|r| r.chars().count() <= usize::from(w)), "{w}x{h}: {rows:?}");
    }
    // the first usable size draws the frame again, typed text included
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(rows[rows.len() - 4].starts_with('╭') && rows[rows.len() - 3].contains("typed"), "{rows:?}");
}

#[test]
fn finish_leaves_the_stream_rows_once_and_the_cursor_after_them() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(Scroll::new(60, 15)).unwrap();
    screen.insert(&numbered(0, 25)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    screen.finish().unwrap();
    let mut backend = screen.backend_mut();
    let rows = screen_rows(&backend.inner);
    assert!(!rows.iter().any(|r| r.starts_with('╭') || r.starts_with('╰') || r.starts_with(" ● ")), "{rows:?}");
    let shown = rows.iter().filter(|r| r.starts_with("row ")).count();
    assert_eq!(rows[..shown].iter().filter(|r| r.starts_with("row ")).count(), shown, "the rows are contiguous at the top");
    let all: Vec<String> = backend.lines.iter().chain(&rows).filter(|r| r.starts_with("row ")).cloned().collect();
    assert_eq!(all, expected(25));
    assert_eq!(backend.get_cursor_position().unwrap(), Position::new(0, shown as u16), "the prompt follows the last row");
}

// ---- the fix pass for the W29 review (findings 1 to 10) ----

fn cursor(screen: &Screen<Scroll>) -> Position {
    screen.backend_mut().get_cursor_position().unwrap()
}

fn idle_app() -> App {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Manual));
    app
}

fn with_agents(app: &mut App, n: usize) {
    for i in 0..n {
        app.on_event(&Event::SubagentStarted {
            agent: AgentId::from(format!("a{i}").as_str()),
            role: Role::Worker,
            task: Some(format!("T{i}").as_str().into()),
            session: None,
        });
    }
}

/// Every transcript row (`row NNN`) in the scrollback, then anywhere on the screen.
fn all_rows(backend: &Scroll) -> Vec<String> {
    let screen = screen_rows(&backend.inner);
    backend.lines.iter().chain(&screen).filter(|r| r.starts_with("row ")).cloned().collect()
}

#[test]
fn the_hidden_cursor_is_parked_at_the_viewport_origin_after_every_draw() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    screen.draw(&app, now).unwrap();
    assert_eq!(cursor(&screen), Position::ORIGIN, "the first draw");
    screen.insert(&numbered(0, 80)).unwrap();
    screen.draw(&app, now).unwrap();
    assert_eq!(cursor(&screen), Position::ORIGIN, "after the stream overflowed");
    screen.backend_mut().inner.resize(60, 20);
    screen.draw(&app, now).unwrap();
    assert_eq!(cursor(&screen), Position::ORIGIN, "after a resize");
}

#[test]
fn resize_refresh_and_clear_erase_below_the_origin_never_the_whole_screen() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    screen.insert(&numbered(0, 60)).unwrap();
    screen.draw(&app, now).unwrap();
    screen.backend_mut().clears.clear();
    screen.backend_mut().inner.resize(60, 20);
    screen.draw(&app, now).unwrap();
    screen.refresh().unwrap();
    screen.clear_screen().unwrap();
    screen.draw(&app, now).unwrap();
    let clears = screen.backend().clears.clone();
    assert!(!clears.is_empty(), "the screen was erased");
    let want = (ClearType::AfterCursor, Position::ORIGIN);
    assert!(clears.iter().all(|c| *c == want), "only erase-below from the origin: {clears:?}");
}

#[test]
fn tall_chrome_loses_no_transcript_row() {
    let mut app = idle_app();
    with_agents(&mut app, 3);
    app.input.newline();
    app.input.newline();
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    for chunk in 0..10 {
        screen.insert(&numbered(chunk * 10, chunk * 10 + 10)).unwrap();
        screen.draw(&app, now).unwrap();
    }
    assert_eq!(all_rows(&screen.backend()), expected(100), "every row is on screen or in the scrollback");
    // the chrome shrinks again: still nothing lost, nothing repeated
    app.input.clear();
    screen.draw(&app, now).unwrap();
    assert_eq!(all_rows(&screen.backend()), expected(100));
}

#[test]
fn the_input_text_is_clipped_last_on_a_short_terminal() {
    let mut app = idle_app();
    with_agents(&mut app, 7);
    app.input.insert_str("alpha");
    app.input.newline();
    app.input.insert_str("beta");
    let mut screen = Screen::new(Scroll::new(60, 15)).unwrap();
    screen.insert(&numbered(0, 30)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend().inner);
    assert!(rows.iter().any(|r| r.contains("alpha")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("beta")), "{rows:?}");
    assert!(rows.iter().any(|r| r.starts_with('╭')) && rows.iter().any(|r| r.starts_with('╰')), "{rows:?}");
    assert!(rows.iter().any(|r| r.starts_with(" ● manual")), "the mode line is kept before the agents rows: {rows:?}");
}

#[test]
fn finish_writes_no_trailing_blank_cells() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(60, 14)).unwrap();
    screen.insert(&numbered(0, 5)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    screen.backend_mut().drawn.clear();
    screen.finish().unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend.inner);
    assert!(!backend.drawn.is_empty(), "the tail rows were written");
    for (x, y) in &backend.drawn {
        let len = rows[usize::from(*y)].chars().count();
        assert!(usize::from(*x) < len, "cell ({x},{y}) is past the end of {:?}", rows[usize::from(*y)]);
    }
}

#[test]
fn a_line_pushed_in_part_re_wraps_as_one_line_after_widening() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(60, 15)).unwrap();
    // 22 five-column words: rows of 12 and 10 words at 60 columns, one row at 120
    let words: Vec<String> = (0..22).map(|n| format!("w{n:03}")).collect();
    let mut lines = vec![status(words.join(" "))];
    // 2 + 10 rows are one more than the 11-row stream area holds
    lines.extend(numbered(0, 10));
    screen.insert(&lines).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    assert_eq!(screen.backend().lines, [words[..12].join(" ")], "the first row of the paragraph was pushed");
    screen.backend_mut().inner.resize(120, 15);
    screen.refresh().unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend().inner);
    let hit: Vec<&String> = rows.iter().filter(|r| r.contains("w012") || r.contains("w021")).collect();
    assert_eq!(hit, [&words[12..].join(" ")], "the remainder is one row: {rows:?}");
    assert_eq!(rows[0], words[12..].join(" "), "and the first row of the stream: {rows:?}");
}

#[test]
fn a_failed_cursor_position_read_does_not_end_the_session_on_a_resize() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(80, 24)).unwrap();
    let now = Instant::now();
    screen.insert(&numbered(0, 40)).unwrap();
    screen.draw(&app, now).unwrap();
    screen.backend_mut().no_cursor_read = true;
    screen.backend_mut().inner.resize(60, 20);
    screen.draw(&app, now).unwrap();
    screen.refresh().unwrap();
    screen.draw(&app, now).unwrap();
    let rows = screen_rows(&screen.backend().inner);
    assert_pinned(&rows, 60, "after the resize");
    assert_eq!(rows.len(), 20);
}

#[test]
fn the_tail_is_wrapped_once_per_draw() {
    let app = idle_app();
    let mut screen = Screen::new(Scroll::new(80, 40)).unwrap();
    let now = Instant::now();
    view::reset_wraps();
    screen.insert(&numbered(0, 30)).unwrap();
    screen.draw(&app, now).unwrap();
    screen.draw(&app, now).unwrap();
    assert_eq!(view::wraps(), 30, "each line is wrapped once while the width and the tail stand");
}

#[tokio::test(flavor = "current_thread")]
async fn no_full_draw_follows_the_end_of_the_session() {
    let (front, engine) = channel(64);
    let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    engine.events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
    engine.events.send(Event::SessionEnded).await.unwrap();
    drive(&mut screen, front, info(), keys).await.unwrap();
    assert_eq!(screen.term.get_frame().count(), 1, "only the first frame was drawn");
}
