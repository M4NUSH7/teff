//! The one surface every overlay stands on: a centred panel with a title, and the rows, tabs and
//! search field the menus, the stats screen, the palette and the notices share.

#![allow(dead_code, reason = "the overlays of the full screen draw through it")]

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style as RStyle;
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use teff_core::protocol::MenuTab;

use super::palette;
use super::theme::{self, Token};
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

/// Draws every cell of `area` in the dim colour; the panel is cleared over it. Nothing without colour.
pub fn dim_behind(frame: &mut Frame, area: Rect) {
    if let Some(color) = theme::color_at(Token::Dim, theme::depth(), true) {
        frame.buffer_mut().set_style(area, RStyle::default().fg(color));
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

/// The tab names two spaces apart, the open one bold and the others dim, cut from the far side so that the open one shows.
pub fn tabs(tabs: &[MenuTab], at: usize, width: u16) -> RLine<'static> {
    let width = usize::from(width);
    let open = at.min(tabs.len().saturating_sub(1));
    let mut from = 0;
    while from < open {
        let shown: usize = tabs[from..=open].iter().map(|t| width_of(&t.label)).sum::<usize>() + 2 * (open - from);
        if shown <= width {
            break;
        }
        from += 1;
    }
    let mut spans = Vec::new();
    for (i, tab) in tabs.iter().enumerate().skip(from) {
        if i > from {
            spans.push(RSpan::raw("  "));
        }
        let style = if i == open { Style::Bold } else { Style::Dim };
        spans.push(RSpan::styled(tab.label.clone(), palette::style(style)));
    }
    RLine::from(cut(spans, width))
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
