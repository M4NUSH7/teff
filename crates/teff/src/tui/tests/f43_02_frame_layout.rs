//! Frozen tests of the full frame: geometry, the foot row and one draw over a buffer.

use std::time::Instant;

use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;
use ratatui::{Terminal, TerminalOptions, Viewport};
use teff_core::protocol::Role;
use unicode_width::UnicodeWidthStr;

use super::{app, screen_rows, tool, usage};
use crate::tui::activity::ActivityState;
use crate::tui::app::App;
use crate::tui::block::FooterState;
use crate::tui::frame::{self, FrameParts, geometry};

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

/// The sample app: `shop-api` on `main`, context 41%, `$0.18`, 12 turns, model `model-x`.
fn sample_app() -> App {
    let mut app = app();
    app.on_event(&usage(38, 62, 0.18, 0.41, "provider/model-x"));
    app.turns = 12;
    app
}

fn parts(tail: Vec<RLine<'static>>, following: bool) -> FrameParts {
    FrameParts {
        tail,
        following,
        scrolled: !following,
        below: 0,
        home: false,
        activity: ActivityState::default(),
        footer: FooterState::Keys,
    }
}

fn filled(c: char, width: u16, rows: usize) -> Vec<RLine<'static>> {
    (0..rows).map(|_| RLine::from(c.to_string().repeat(usize::from(width)))).collect()
}

/// The rows of one draw over a terminal of `width` x `height`.
fn render(app: &App, parts: &FrameParts, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| frame::draw(f, app, parts, Instant::now())).unwrap();
    screen_rows(terminal.backend())
}

fn region(buf: &Buffer, area: Rect) -> Vec<String> {
    (area.top()..area.bottom())
        .map(|y| (area.left()..area.right()).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect()
}

#[test]
fn geometry_none_below_the_floor() {
    assert_eq!(geometry(Rect::new(0, 0, 59, 15)), None);
    assert_eq!(geometry(Rect::new(0, 0, 60, 14)), None);
    assert!(geometry(Rect::new(0, 0, 60, 15)).is_some());
}

#[test]
fn geometry_keeps_the_outer_margin() {
    for w in [60, 80, 99, 100, 120, 200] {
        for h in [15, 23, 24, 40] {
            let g = geometry(Rect::new(0, 0, w, h)).unwrap_or_else(|| panic!("{w}x{h}"));
            let (cols, rows) = (if w < 100 { 1 } else { 2 }, u16::from(h >= 24));
            assert_eq!((g.body.x, g.body.y), (cols, rows), "{w}x{h}");
            assert_eq!((g.body.width, g.body.height), (w - 2 * cols, h - 2 * rows), "{w}x{h}");
        }
    }
}

#[test]
fn the_foot_row_is_the_last_row_of_the_body() {
    let app = sample_app();
    for w in WIDTHS {
        let mut p = parts(Vec::new(), true);
        p.footer = FooterState::Custom(RLine::from("find: abc"));
        let rows = render(&app, &p, w, 24);
        assert!(rows[22].trim_start().starts_with("find: abc"), "{w}: the body ends on row 22 of 24: {rows:?}");
        assert!(rows[23].is_empty() && rows[0].is_empty(), "{w}: the margin rows are blank: {rows:?}");
        let mut long = parts(Vec::new(), true);
        long.footer = FooterState::Custom(RLine::from("c".repeat(100)));
        let rows = render(&app, &long, w, 24);
        let cols = if w < 100 { 1 } else { 2 };
        assert!(UnicodeWidthStr::width(rows[22].as_str()) <= usize::from(w - cols), "{w}: a custom row is cut to the body: {:?}", rows[22]);
    }
}

#[test]
fn draw_never_writes_outside_the_area() {
    let app = sample_app();
    for w in WIDTHS {
        let area = Rect::new(3, 2, w, 24);
        let backend = TestBackend::new(w + 10, 30);
        let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport: Viewport::Fixed(area) }).unwrap();
        let p = parts(filled('L', w + 30, 30), true);
        terminal.draw(|f| frame::draw(f, &app, &p, Instant::now())).unwrap();
        let buf = terminal.backend().buffer();
        for y in buf.area.top()..buf.area.bottom() {
            for x in buf.area.left()..buf.area.right() {
                let inside = x >= area.left() && x < area.right() && y >= area.top() && y < area.bottom();
                assert!(inside || buf[(x, y)] == Cell::default(), "{w}: ({x}, {y}) is outside the frame and was written");
            }
        }
        let rows = region(buf, area);
        assert!(rows[0].is_empty(), "{w}: the first row of the area is the margin: {rows:?}");
        assert!(rows[1].trim_start().starts_with('L'), "{w}: the transcript starts under the margin: {rows:?}");
        assert!(rows[22].contains("/ commands"), "{w}: the foot row is the last row of the body: {rows:?}");
        for row in &rows {
            assert!(UnicodeWidthStr::width(row.as_str()) <= usize::from(w), "{w}: {row:?}");
        }
    }
}

#[test]
fn below_the_floor_only_the_notice() {
    let app = sample_app();
    let p = parts(filled('L', 59, 30), true);
    let rows = render(&app, &p, 59, 20);
    assert_eq!(rows[0], "Terminal too small: 59x20, needs 60x15");
    assert_eq!(rows[1], "Ctrl+C quits");
    assert!(rows[2..].iter().all(String::is_empty), "{rows:?}");
}

#[test]
fn hidden_live_rows_when_scrolled() {
    let mut app = sample_app();
    app.on_event(&tool("c1", Role::Worker, Some("T1"), "edit", "src/live_only.rs"));
    let following = render(&app, &parts(Vec::new(), true), 80, 24);
    assert!(following.iter().any(|r| r.contains("src/live_only.rs")), "a running call is drawn: {following:?}");
    let scrolled = render(&app, &parts(Vec::new(), false), 80, 24);
    assert!(!scrolled.iter().any(|r| r.contains("src/live_only.rs")), "and hidden while scrolled: {scrolled:?}");
}

#[test]
fn rows_below_show_in_the_status_row_while_scrolled() {
    let app = sample_app();
    let mut p = parts(filled('L', 40, 5), false);
    p.below = 7;
    let rows = render(&app, &p, 80, 24);
    assert!(rows.iter().any(|r| r.contains("7 rows below")), "the status row counts the rows below: {rows:?}");
    p.following = true;
    p.scrolled = false;
    let rows = render(&app, &p, 80, 24);
    assert!(!rows.iter().any(|r| r.contains("rows below")), "{rows:?}");
}
