//! The one surface every overlay stands on: a centred panel with a title, and the rows, tabs and
//! search field the menus, the stats screen, the palette and the notices share.

#![allow(dead_code, reason = "the overlays of the full screen draw through it")]

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use teff_core::protocol::MenuTab;

use super::menu::MenuState;
use super::palette;
use super::parts;
use super::space::{self, Size};
use super::theme::{self, Depth, Token};
use super::view::width_of;
use crate::transcript::Style;

/// Columns between the panel's edge and the text of an overlay.
const INSET: u16 = 4;

fn spans_width(spans: &[RSpan<'_>]) -> usize {
    spans.iter().map(|s| width_of(&s.content)).sum()
}

/// `spans` cut to `width` columns, ending in `\u{2026}` when anything was cut.
fn cut(spans: Vec<RSpan<'static>>, width: usize) -> Vec<RSpan<'static>> {
    if spans_width(&spans) <= width {
        return spans;
    }
    if width == 0 {
        return Vec::new();
    }
    let mut left = width - 1;
    let mut out = Vec::new();
    for span in spans {
        let mut piece = String::new();
        let mut cutting = false;
        for c in span.content.chars() {
            let mut buf = [0u8; 4];
            let w = width_of(c.encode_utf8(&mut buf));
            if w > left {
                cutting = true;
                break;
            }
            left -= w;
            piece.push(c);
        }
        if cutting {
            piece.push('\u{2026}');
            out.push(RSpan::styled(piece, span.style));
            return out;
        }
        out.push(RSpan::styled(piece, span.style));
    }
    out
}

/// `left` and `right` on one row of `width` columns; the left part is cut first.
fn fit(left: Vec<RSpan<'static>>, right: Vec<RSpan<'static>>, width: usize) -> Vec<RSpan<'static>> {
    let right_width = spans_width(&right);
    if right_width + 1 >= width {
        return cut(left, width);
    }
    let mut row = cut(left, width - right_width - 1);
    let gap = width - right_width - spans_width(&row);
    row.push(RSpan::raw(" ".repeat(gap)));
    row.extend(right);
    row
}

// [SOT:tui:overlay] the panel of an overlay: cleared, painted, titled; returns the rect of its content
/// Draws the panel centred in `area` and returns its inner rect.
pub fn surface(frame: &mut Frame, area: Rect, title: &str, width: u16, height: u16) -> Rect {
    dim_behind(frame, area);
    let w = width.min(area.width);
    let h = height.min(area.height);
    let at = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    frame.render_widget(Clear, at);
    match palette::surface(Token::Panel) {
        Some(bg) => frame.buffer_mut().set_style(at, RStyle::default().bg(bg)),
        None => frame.render_widget(Block::bordered().border_type(BorderType::Rounded), at),
    }
    let text_width = w.saturating_sub(2 * INSET);
    if h > 1 && text_width > 0 {
        let title_row = fit(
            vec![RSpan::styled(title.to_owned(), palette::style(Style::Bold))],
            vec![RSpan::styled("esc", palette::style(Style::Dim))],
            usize::from(text_width),
        );
        frame.render_widget(
            Paragraph::new(RLine::from(title_row)),
            Rect::new(at.x + INSET, at.y + 1, text_width, 1),
        );
    }
    Rect::new(at.x + INSET, at.y + 3, text_width, h.saturating_sub(4))
}

/// A panel that stands from row 0: a tiny screen with colour has no blank row above the title.
pub fn compact(size: Size) -> bool {
    size.tiny() && palette::surface(Token::Panel).is_some()
}

// [SOT:tui:too-small] what a menu says in a window with no room for its panel
pub fn too_small(frame: &mut Frame, area: Rect, menu: &MenuState) {
    let asks_key = menu.editor.as_ref().is_some_and(|e| e.secret)
        || menu.keys.iter().any(|k| k.prompt.as_ref().is_some_and(|p| p.secret));
    if !asks_key {
        return;
    }
    let lines: Vec<RLine<'static>> = parts::wrap_at("Make the window larger to enter a key", usize::from(area.width))
        .into_iter()
        .map(RLine::from)
        .collect();
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines), area);
}

/// Blanks, down to the screen ground, what stands beside the panel on a row of a bar block.
fn clear_beside(buf: &mut Buffer, area: Rect, at: Rect) {
    let ground = palette::surface(Token::Ground).unwrap_or(Color::Reset);
    for y in at.top()..at.bottom() {
        let first = (area.left()..area.right()).map(|x| buf[(x, y)].symbol()).find(|s| *s != " ");
        if first != Some("\u{2503}") {
            continue;
        }
        for x in (area.left()..at.left()).chain(at.right()..area.right()) {
            buf[(x, y)].set_symbol(" ").bg = ground;
        }
    }
}

// [SOT:tui:menu-panel] the panel of a menu: as wide as asked, as high as the table allows, centred on the whole screen
pub fn panel(frame: &mut Frame, area: Rect, title: &str, width: u16, height: u16) -> Rect {
    dim_behind(frame, area);
    let size = Size::of(area.width, area.height);
    let w = width.min(area.width);
    let h = size.panel_h(height);
    let at = Rect::new(area.x + (area.width - w) / 2, area.y + size.panel_y(h), w, h).intersection(area);
    if title == crate::commands_decision::TITLE {
        clear_beside(frame.buffer_mut(), area, at);
    }
    frame.render_widget(Clear, at);
    match palette::surface(Token::Panel) {
        Some(bg) => frame.buffer_mut().set_style(at, RStyle::default().bg(bg)),
        None => frame.render_widget(Block::bordered().border_type(BorderType::Rounded), at),
    }
    let lead = if compact(size) { 0 } else { space::PAD };
    let text_width = at.width.saturating_sub(2 * space::IN);
    if at.height > lead && text_width > 0 {
        let title_row = fit(
            vec![RSpan::styled(title.to_owned(), palette::style(Style::Bold))],
            vec![RSpan::styled("esc", palette::style(Style::Dim))],
            usize::from(text_width),
        );
        frame.render_widget(Paragraph::new(RLine::from(title_row)), Rect::new(at.x + space::IN, at.y + lead, text_width, 1));
    }
    at
}

/// Dims what stands behind a panel
pub fn dim_behind(frame: &mut Frame, area: Rect) {
    if theme::depth() != Depth::TrueColor {
        if let Some(color) = theme::color_at(Token::Dim, theme::depth(), true) {
            frame.buffer_mut().set_style(area, RStyle::default().fg(color));
        }
        return;
    }
    let text = theme::text_color();
    let buf = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &mut buf[(x, y)];
            let ink = if theme::is_unset(cell.fg) { text } else { cell.fg };
            cell.fg = theme::scaled(ink, space::DIM_TEXT);
            cell.bg = theme::scaled(cell.bg, space::DIM_GROUND);
            cell.modifier = Modifier::empty();
        }
    }
}

/// One row of a list: the bar of a selected row, a space, `left` cut to fit and `right` flush right.
pub fn row(left: Vec<RSpan<'static>>, right: Vec<RSpan<'static>>, width: u16, selected: bool) -> RLine<'static> {
    let width = usize::from(width);
    let bar = if selected {
        RSpan::styled("\u{2503}", palette::style(Style::Path))
    } else {
        RSpan::raw(" ")
    };
    let mut spans = vec![bar, RSpan::raw(" ")];
    spans.extend(fit(left, right, width.saturating_sub(2)));
    let used = spans_width(&spans);
    spans.push(RSpan::raw(" ".repeat(width.saturating_sub(used))));
    if selected {
        let chosen = palette::selected();
        for span in &mut spans {
            span.style = span.style.patch(chosen);
        }
    }
    RLine::from(spans)
}

/// The tab names three apart, the open one cyan and bold; `at` is `None` while no tab is open. When they do not fit the open one shows and `+N` counts the rest.
pub fn tabs(tabs: &[MenuTab], at: Option<usize>, width: u16) -> RLine<'static> {
    let labels: Vec<&str> = tabs.iter().map(|t| t.label.as_str()).collect();
    parts::tabs(&labels, at, usize::from(width))
}

/// The search row: the typed text and a block cursor, or the cursor and the placeholder dim.
pub fn field(query: &str, placeholder: &str, width: u16) -> RLine<'static> {
    let cursor = RSpan::styled("\u{2588}", palette::style(Style::Path));
    let spans = if query.is_empty() {
        vec![cursor, RSpan::styled(placeholder.to_owned(), palette::style(Style::Dim))]
    } else {
        vec![RSpan::styled(query.to_owned(), palette::style(Style::Plain)), cursor]
    };
    RLine::from(cut(spans, usize::from(width)))
}
