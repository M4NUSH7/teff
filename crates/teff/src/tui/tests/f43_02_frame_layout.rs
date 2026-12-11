//! Frozen tests of the full frame: geometry, header, footer, prompt title and one draw over a buffer.

use std::time::Instant;

use ratatui::backend::TestBackend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;
use ratatui::{Terminal, TerminalOptions, Viewport};
use teff_core::protocol::{PermissionMode, Role};
use unicode_width::UnicodeWidthStr;

use super::{app, screen_rows, tool, type_text, usage};
use crate::tui::app::App;
use crate::tui::block::{FooterState, SidebarMode};
use crate::tui::frame::{self, FrameParts, footer_row, geometry, header_row, prompt_title};

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

/// The sample app: `shop-api` on `main`, context 41%, `$0.18`, 12 turns, model `model-x`.
fn sample_app() -> App {
    let mut app = app();
    app.on_event(&usage(38, 62, 0.18, 0.41, "provider/model-x"));
    app.turns = 12;
    app
}

fn text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn parts(tail: Vec<RLine<'static>>, following: bool, sidebar: Option<(SidebarMode, Vec<RLine<'static>>)>) -> FrameParts {
    FrameParts { tail, following, sidebar, footer: FooterState::Keys }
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
    assert_eq!(geometry(Rect::new(0, 0, 59, 15), SidebarMode::Hidden), None);
    assert_eq!(geometry(Rect::new(0, 0, 60, 14), SidebarMode::Hidden), None);
    assert!(geometry(Rect::new(0, 0, 60, 15), SidebarMode::Hidden).is_some());
}

#[test]
fn geometry_partitions_the_area() {
    for w in WIDTHS {
        for h in [24, 40] {
            let area = Rect::new(0, 0, w, h);
            for mode in [SidebarMode::Hidden, SidebarMode::Column, SidebarMode::Overlay] {
                let g = geometry(area, mode).unwrap_or_else(|| panic!("{w}x{h} {mode:?}"));
                let label = format!("{w}x{h} {mode:?}");
                assert_eq!(g.header.height + g.body.height + g.footer.height, h, "{label}");
                assert_eq!((g.header.y, g.body.y, g.footer.y), (0, 1, h - 1), "{label}");
                assert_eq!((g.header.width, g.footer.width, g.body.width), (w, w, w), "{label}");
                match mode {
                    SidebarMode::Column => {
                        let side = g.sidebar.expect("a column sidebar");
                        assert_eq!(g.transcript.width + 1 + side.width, g.body.width, "{label}");
                        assert_eq!(side.right(), g.body.right(), "{label}");
                        assert_eq!((side.y, side.height), (g.body.y, g.body.height), "{label}");
                        assert_eq!((g.transcript.x, g.transcript.height), (g.body.x, g.body.height), "{label}");
                    }
                    SidebarMode::Hidden => {
                        assert_eq!(g.transcript, g.body, "{label}");
                        assert_eq!(g.sidebar, None, "{label}");
                    }
                    SidebarMode::Overlay => assert_eq!(g.transcript, g.body, "{label}"),
                }
            }
        }
    }
}

#[test]
fn column_sidebar_takes_32_columns() {
    let g = geometry(Rect::new(0, 0, 120, 40), SidebarMode::Column).expect("geometry at 120x40");
    assert_eq!(g.sidebar.expect("a sidebar").width, 32);
    assert_eq!(g.transcript.width, 87);
}

#[test]
fn overlay_leaves_the_transcript_whole() {
    let g = geometry(Rect::new(0, 0, 100, 30), SidebarMode::Overlay).expect("geometry at 100x30");
    assert_eq!(g.transcript, g.body);
    assert_eq!(g.sidebar.expect("a sidebar").width, 32, "min(32, 50)");
    let g = geometry(Rect::new(0, 0, 60, 30), SidebarMode::Overlay).expect("geometry at 60x30");
    assert_eq!(g.sidebar.expect("a sidebar").width, 30, "half of a narrow body");
}

#[test]
fn header_fits_and_keeps_the_right_side() {
    let mut app = sample_app();
    app.project = "x".repeat(120);
    for w in WIDTHS {
        let row = text(&header_row(&app, w));
        let right = if w >= 120 { "41% ctx \u{b7} $0.18 \u{b7} 12 t" } else { "41% \u{b7} $0.18" };
        assert!(UnicodeWidthStr::width(row.as_str()) <= usize::from(w), "{w}: {row:?}");
        assert!(row.ends_with(right), "{w}: {row:?} must end with {right:?}");
    }
}

#[test]
fn header_text_changes_at_120() {
    let app = sample_app();
    let narrow = text(&header_row(&app, 119));
    let wide = text(&header_row(&app, 120));
    assert!(narrow.ends_with("41% \u{b7} $0.18"), "{narrow:?}");
    assert!(wide.ends_with("41% ctx \u{b7} $0.18 \u{b7} 12 t"), "{wide:?}");
    assert!(wide.starts_with("shop-api \u{b7} main"), "{wide:?}");
}

#[test]
fn footer_text_changes_at_120() {
    let long = "ctrl+p palette  shift+tab mode  esc back";
    let short = "ctrl+p  shift+tab  esc";
    assert_eq!(text(&footer_row(120, &FooterState::Keys)).trim_end(), long);
    assert_eq!(text(&footer_row(119, &FooterState::Keys)).trim_end(), short);
    let scrolled = text(&footer_row(120, &FooterState::Scrolled));
    assert!(scrolled.contains("scrolled \u{b7} ctrl+end to follow"), "{scrolled:?}");
    assert!(!scrolled.contains("ctrl+p"), "{scrolled:?}");
    let custom = text(&footer_row(120, &FooterState::Custom(RLine::from("find: abc"))));
    assert!(custom.starts_with("find: abc") && !custom.contains("ctrl+p"), "{custom:?}");
    let cut = footer_row(40, &FooterState::Custom(RLine::from("c".repeat(100))));
    assert!(UnicodeWidthStr::width(text(&cut).as_str()) <= 40, "a custom row is cut to the width");
}

#[test]
fn prompt_title_names_mode_and_model() {
    let mut app = sample_app();
    assert_eq!(prompt_title(&app), "manual \u{b7} model-x");
    app.mode = PermissionMode::Auto;
    assert_eq!(prompt_title(&app), "auto \u{b7} model-x");
    app.mode = PermissionMode::Yolo;
    assert_eq!(prompt_title(&app), "yolo \u{b7} model-x");
    app.mode = PermissionMode::Manual;

    let top_border = |rows: &[String]| rows.iter().find(|r| r.contains('\u{256d}')).cloned().expect("the prompt frame");
    let rows = render(&app, &parts(Vec::new(), true, None), 80, 24);
    assert!(top_border(&rows).contains("manual \u{b7} model-x"), "{rows:?}");
    type_text(&mut app, "!ls");
    let rows = render(&app, &parts(Vec::new(), true, None), 80, 24);
    let border = top_border(&rows);
    assert!(border.contains("shell") && !border.contains("manual"), "the shell label wins: {border:?}");
}

#[test]
fn draw_never_writes_outside_the_area() {
    let app = sample_app();
    for w in WIDTHS {
        let area = Rect::new(3, 2, w, 24);
        let backend = TestBackend::new(w + 10, 30);
        let mut terminal = Terminal::with_options(backend, TerminalOptions { viewport: Viewport::Fixed(area) }).unwrap();
        let side = (w >= 120).then(|| (SidebarMode::Column, filled('S', 40, 30)));
        let p = parts(filled('L', w + 30, 30), true, side);
        terminal.draw(|f| frame::draw(f, &app, &p, Instant::now())).unwrap();
        let buf = terminal.backend().buffer();
        for y in buf.area.top()..buf.area.bottom() {
            for x in buf.area.left()..buf.area.right() {
                let inside = x >= area.left() && x < area.right() && y >= area.top() && y < area.bottom();
                assert!(inside || buf[(x, y)] == Cell::default(), "{w}: ({x}, {y}) is outside the frame and was written");
            }
        }
        let rows = region(buf, area);
        assert!(rows[0].contains("shop-api"), "{w}: the header is the first row of the area: {rows:?}");
        assert!(rows[23].contains("ctrl+p"), "{w}: the footer is the last row of the area: {rows:?}");
        for row in &rows {
            assert!(UnicodeWidthStr::width(row.as_str()) <= usize::from(w), "{w}: {row:?}");
        }
    }
}

#[test]
fn below_the_floor_only_the_notice() {
    let app = sample_app();
    let p = parts(filled('L', 59, 30), true, None);
    let rows = render(&app, &p, 59, 20);
    assert_eq!(rows[0], "Terminal too small: 59x20, needs 60x15");
    assert_eq!(rows[1], "Ctrl+C quits");
    assert!(rows[2..].iter().all(String::is_empty), "{rows:?}");
}

#[test]
fn hidden_live_rows_when_scrolled() {
    let mut app = sample_app();
    app.on_event(&tool("c1", Role::Worker, Some("T1"), "edit", "src/live_only.rs"));
    let following = render(&app, &parts(Vec::new(), true, None), 80, 24);
    assert!(following.iter().any(|r| r.contains("src/live_only.rs")), "a running call is drawn: {following:?}");
    let scrolled = render(&app, &parts(Vec::new(), false, None), 80, 24);
    assert!(!scrolled.iter().any(|r| r.contains("src/live_only.rs")), "and hidden while scrolled: {scrolled:?}");
}

#[test]
fn sidebar_overlay_clears_what_is_under_it() {
    let app = sample_app();
    let area = Rect::new(0, 0, 100, 30);
    let side = geometry(area, SidebarMode::Overlay).and_then(|g| g.sidebar).expect("an overlay rect");
    let rows = vec![RLine::from("sidebar row one"), RLine::from("sidebar row two")];
    let p = parts(filled('T', 100, 30), true, Some((SidebarMode::Overlay, rows)));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| frame::draw(f, &app, &p, Instant::now())).unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(0, 1)].symbol(), "T", "the transcript is drawn outside the sidebar");
    for y in side.top()..side.bottom() {
        for x in side.left()..side.right() {
            assert_ne!(buf[(x, y)].symbol(), "T", "({x}, {y}) shows the transcript through the overlay");
        }
    }
    assert!(region(buf, side).iter().any(|r| r.contains("sidebar row one")), "the overlay's rows are drawn");
}
