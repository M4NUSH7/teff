//! Frozen tests of the dialog stack: key routing, depth and the drawn box.

use crossterm::event::KeyCode;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line as RLine;
use ratatui::widgets::Paragraph;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::key;
use crate::tui::block::{Action, Keyed};
use crate::tui::cmdpalette::{Item, PaletteState};
use crate::tui::dialog::{self, Dialog, DialogStack};
use crate::tui::palette;
use crate::tui::theme::Token;

const WIDTHS: [u16; 4] = [60, 80, 120, 200];

fn notice(title: &str) -> Dialog {
    Dialog::Notice { title: title.into(), rows: vec!["first row of the notice".into(), "second row".into()] }
}

fn stack_of(titles: &[&str]) -> DialogStack {
    let mut stack = DialogStack::default();
    for t in titles {
        stack.push(notice(t));
    }
    stack
}

/// The buffer after drawing `stack` in `area`, over a terminal `size` wide and high, optionally over a fill of `X`.
fn render(stack: &DialogStack, area: Rect, size: (u16, u16), fill: bool) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    terminal
        .draw(|frame| {
            if fill {
                let rows: Vec<RLine<'static>> =
                    (0..size.1).map(|_| RLine::from("X".repeat(usize::from(size.0)))).collect();
                frame.render_widget(Paragraph::new(rows), frame.area());
            }
            dialog::draw(frame, area, stack);
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

fn symbol(buf: &Buffer, x: u16, y: u16) -> &str {
    buf[(x, y)].symbol()
}

/// The rectangle of the panel in `buf`: the cells on the `Panel` ground, which the frame draws with no border.
fn box_of(buf: &Buffer) -> Rect {
    let area = buf.area;
    let panel = palette::surface(Token::Panel).expect("tests draw in truecolor, which has a panel ground");
    let mut corners: Option<(u16, u16, u16, u16)> = None;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if buf[(x, y)].bg == panel {
                let (x1, y1, x2, y2) = corners.unwrap_or((x, y, x, y));
                corners = Some((x1.min(x), y1.min(y), x2.max(x), y2.max(y)));
            }
        }
    }
    let (x1, y1, x2, y2) = corners.expect("no cell on the panel ground");
    Rect::new(x1, y1, x2 - x1 + 1, y2 - y1 + 1)
}

fn row_text(buf: &Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to).map(|x| symbol(buf, x, y)).collect()
}

#[test]
fn empty_stack_passes_keys() {
    let mut stack = DialogStack::default();
    assert_eq!(stack.on_key(key(KeyCode::Char('x'))), Keyed::Pass);
    assert_eq!(stack.on_key(key(KeyCode::Esc)), Keyed::Pass);
    assert!(stack.is_empty());
}

#[test]
fn open_dialog_takes_every_key() {
    for code in [KeyCode::Char('x'), KeyCode::Up, KeyCode::Tab] {
        let mut stack = stack_of(&["n"]);
        let keyed = stack.on_key(key(code));
        assert!(matches!(keyed, Keyed::Taken | Keyed::Do(_)), "{code:?} gave {keyed:?}");
        assert_eq!(stack.len(), 1, "{code:?} leaves the notice open");
    }
}

#[test]
fn esc_pops_one_level() {
    let mut stack = stack_of(&["lower", "upper"]);
    assert_ne!(stack.on_key(key(KeyCode::Esc)), Keyed::Pass);
    assert_eq!(stack.len(), 1);
    assert!(matches!(stack.top(), Some(Dialog::Notice { title, .. }) if title == "lower"));
    assert_ne!(stack.on_key(key(KeyCode::Esc)), Keyed::Pass);
    assert!(stack.is_empty());
}

#[test]
fn notice_closes_on_enter_and_q() {
    for code in [KeyCode::Enter, KeyCode::Char('q')] {
        let mut stack = stack_of(&["n"]);
        assert_ne!(stack.on_key(key(code)), Keyed::Pass, "{code:?}");
        assert!(stack.is_empty(), "{code:?} pops the notice");
    }
}

#[test]
fn palette_run_pops_and_returns_the_action() {
    let palette = PaletteState {
        rows: vec![Item { label: "Scroll to top".into(), hint: String::new(), action: Action::Top }],
        shown: vec![0],
        ..PaletteState::default()
    };
    let mut stack = stack_of(&["below"]);
    stack.push(Dialog::Palette(palette));
    assert_eq!(stack.len(), 2);
    assert_eq!(stack.on_key(key(KeyCode::Enter)), Keyed::Do(Action::Top));
    assert_eq!(stack.len(), 1, "the palette is popped and the notice below stays");
}

#[test]
fn depth_is_capped_at_four() {
    let mut stack = stack_of(&["n0", "n1", "n2", "n3", "n4"]);
    assert_eq!(stack.len(), 4);
    assert!(matches!(stack.top(), Some(Dialog::Notice { title, .. }) if title == "n3"), "the fifth push is ignored");
    stack.clear();
    assert!(stack.is_empty());
}

#[test]
fn draw_is_centred_and_bounded() {
    let stack = stack_of(&["Notice"]);
    for w in WIDTHS {
        let area = Rect::new(2, 1, w, 20);
        let buf = render(&stack, area, (w + 4, 24), false);
        let b = box_of(&buf);
        assert!(b.x >= area.x && b.right() <= area.right() && b.y >= area.y && b.bottom() <= area.bottom(), "{w}: {b:?} outside {area:?}");
        assert!((20..=64).contains(&b.width), "{w}: box is {} wide", b.width);
        assert!(b.height >= 5 && b.height <= area.height - 2, "{w}: box is {} high", b.height);
        let (left, right) = (b.x - area.x, area.right() - b.right());
        assert!(left.abs_diff(right) <= 1, "{w}: margins {left} and {right}");
        let (top, bottom) = (b.y - area.y, area.bottom() - b.bottom());
        assert!(top.abs_diff(bottom) <= 1, "{w}: margins {top} and {bottom} above and below");
        // the panel is the width less 4 columns, at most 64, and the notice's two rows make it 6 rows high
        assert_eq!((b.width, b.height, b.y), ((w - 4).min(64), 6, area.y + 7), "{w}: {b:?}");
        assert!(row_text(&buf, b.y + 1, b.x, b.right()).contains("Notice"), "{w}: the title is on the second row of the panel");
        let inside: String = (b.y..b.bottom()).map(|y| row_text(&buf, y, b.x, b.right())).collect();
        assert!(inside.contains("first row of the notice"), "{w}: the rows are drawn inside");
    }
}

#[test]
fn tiny_area_draws_nothing() {
    let stack = stack_of(&["Notice"]);
    for area in [Rect::new(5, 2, 19, 4), Rect::new(5, 2, 40, 4), Rect::new(5, 2, 19, 8)] {
        let buf = render(&stack, area, (60, 12), false);
        let blank = Buffer::empty(buf.area);
        assert_eq!(buf, blank, "{area:?} is under 20 x 5");
    }
}

#[test]
fn draw_clears_what_is_under_it() {
    let stack = stack_of(&["Notice"]);
    let area = Rect::new(0, 0, 80, 20);
    let buf = render(&stack, area, (80, 20), true);
    let b = box_of(&buf);
    for y in b.y..b.bottom() {
        for x in b.x..b.right() {
            assert_ne!(symbol(&buf, x, y), "X", "({x}, {y}) still shows what was under the box");
        }
    }
    assert_eq!(symbol(&buf, 0, 0), "X", "outside the box the fill stays");
}
