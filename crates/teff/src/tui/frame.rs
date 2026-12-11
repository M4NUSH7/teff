//! The full frame: header row, transcript, optional sidebar column, the prompt chrome and the footer row (43-02).

#![allow(dead_code, reason = "the screen loop of phase 43 draws through this frame from 04")]

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::{Clear, Paragraph};

use super::app::App;
use super::block::{FooterState, SidebarMode};
use super::{palette, view};
use crate::transcript::Style;

/// Columns a column sidebar takes.
const SIDEBAR_COLS: u16 = 32;
/// Columns from which the header and the footer show their long text.
const WIDE: u16 = 120;
const KEYS_LONG: &str = "ctrl+p palette  shift+tab mode  esc back";
const KEYS_SHORT: &str = "ctrl+p  shift+tab  esc";
const SCROLLED: &str = "scrolled \u{b7} ctrl+end to follow";
const FLOOR_QUIT: &str = "Ctrl+C quits";

/// The rectangles of the full frame for one terminal size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub header: Rect,
    pub body: Rect,
    pub transcript: Rect,
    pub sidebar: Option<Rect>,
    pub footer: Rect,
}

/// What one draw of the frame shows, besides the app.
#[derive(Clone, Debug)]
pub struct FrameParts {
    /// The visible window of the store's rows.
    pub tail: Vec<RLine<'static>>,
    /// False while the window is scrolled away from the end: the live rows are not drawn.
    pub following: bool,
    pub sidebar: Option<(SidebarMode, Vec<RLine<'static>>)>,
    pub footer: FooterState,
}

/// The columns `spans` take.
fn columns(spans: &[RSpan<'static>]) -> usize {
    spans.iter().map(|s| RSpan::raw(s.content.as_ref()).width()).sum()
}

/// `row` cut to `width` columns, ending in `…` when anything was cut.
fn cut(row: RLine<'static>, width: usize) -> RLine<'static> {
    if columns(&row.spans) <= width {
        return row;
    }
    let mut left = width.saturating_sub(1);
    let mut spans = Vec::new();
    for span in row.spans {
        let mut piece = String::new();
        for c in span.content.chars() {
            let w = RSpan::raw(c.to_string()).width();
            if w > left {
                break;
            }
            left -= w;
            piece.push(c);
        }
        let cut_short = piece.len() < span.content.len();
        if !piece.is_empty() {
            spans.push(RSpan::styled(piece, span.style));
        }
        if cut_short {
            break;
        }
    }
    if width > 0 {
        spans.push(RSpan::styled("\u{2026}", palette::style(Style::Dim)));
    }
    RLine::from(spans)
}

/// `left` and `right` on one row of `width` columns; the left part is cut first.
fn spread(left: Vec<RSpan<'static>>, right: Vec<RSpan<'static>>, width: usize) -> RLine<'static> {
    let rw = columns(&right);
    if rw + 1 >= width {
        return cut(RLine::from(left), width);
    }
    let mut row = cut(RLine::from(left), width - rw - 1);
    let gap = width - rw - columns(&row.spans);
    if gap > 0 {
        row.spans.push(RSpan::raw(" ".repeat(gap)));
    }
    row.spans.extend(right);
    row
}

// [SOT:tui:geometry] where the header, transcript, sidebar and footer sit; `None` below the floor
pub fn geometry(area: Rect, sidebar: SidebarMode) -> Option<Geometry> {
    if view::floor(area.width, area.height).is_some() {
        return None;
    }
    let header = Rect::new(area.x, area.y, area.width, 1);
    let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
    let (transcript, side) = match sidebar {
        SidebarMode::Hidden => (body, None),
        SidebarMode::Column => {
            let side = Rect::new(body.right() - SIDEBAR_COLS, body.y, SIDEBAR_COLS, body.height);
            let transcript = Rect::new(body.x, body.y, body.width - SIDEBAR_COLS - 1, body.height);
            (transcript, Some(side))
        }
        SidebarMode::Overlay => {
            let w = SIDEBAR_COLS.min(body.width / 2);
            (body, Some(Rect::new(body.right() - w, body.y, w, body.height)))
        }
    };
    Some(Geometry { header, body, transcript, sidebar: side, footer })
}

/// `{project} \u{b7} {branch}` at the left, the context share and cost (and turns from 120 columns) at the right.
pub fn header_row(app: &App, width: u16) -> RLine<'static> {
    let totals = app.totals();
    let project = if app.project.is_empty() { "teff" } else { app.project.as_str() };
    let mut left = vec![RSpan::styled(project.to_owned(), palette::style(Style::Bold))];
    if let Some(branch) = app.branch.as_deref().filter(|b| !b.is_empty()) {
        left.push(RSpan::styled(format!(" \u{b7} {branch}"), palette::style(Style::Dim)));
    }
    let right = if width >= WIDE {
        format!(
            "{}% ctx \u{b7} ${:.2} \u{b7} {} t",
            totals.context_percent(),
            totals.cost_usd,
            app.turns
        )
    } else {
        format!("{}% \u{b7} ${:.2}", totals.context_percent(), totals.cost_usd)
    };
    spread(left, vec![RSpan::styled(right, palette::style(Style::Dim))], usize::from(width))
}

/// The key hints, the scrolled notice or the custom row, cut to `width`.
pub fn footer_row(width: u16, state: &FooterState) -> RLine<'static> {
    let dim = || palette::style(Style::Dim);
    let row = match state {
        FooterState::Keys => {
            let text = if width >= WIDE { KEYS_LONG } else { KEYS_SHORT };
            RLine::from(RSpan::styled(text, dim()))
        }
        FooterState::Scrolled => RLine::from(RSpan::styled(SCROLLED, dim())),
        FooterState::Custom(row) => row.clone(),
    };
    cut(row, usize::from(width))
}

/// `{mode} \u{b7} {model}`, the title of the prompt frame.
pub fn prompt_title(app: &App) -> String {
    format!("{} \u{b7} {}", app.mode.as_str(), app.model_name())
}

/// Draws the sidebar rows into `rect`: a dim rule in Column mode, a cleared rect under an overlay.
fn sidebar_rows(frame: &mut Frame, rect: Rect, mode: SidebarMode, rows: &[RLine<'static>]) {
    match mode {
        SidebarMode::Column => {
            let rule = Rect::new(rect.x.saturating_sub(1), rect.y, 1, rect.height);
            let line = RLine::from(RSpan::styled("\u{2502}", palette::style(Style::Dim)));
            let bar = Text::from(vec![line; usize::from(rect.height)]);
            frame.render_widget(Paragraph::new(bar), rule);
        }
        SidebarMode::Overlay => frame.render_widget(Clear, rect),
        SidebarMode::Hidden => return,
    }
    let rows: Vec<RLine<'static>> = rows
        .iter()
        .take(usize::from(rect.height))
        .map(|row| cut(row.clone(), usize::from(rect.width)))
        .collect();
    if !rows.is_empty() {
        frame.render_widget(Paragraph::new(Text::from(rows)), rect);
    }
}

// [SOT:tui:frame] one draw of the whole screen over one buffer; keeps no state and reads no terminal
pub fn draw(frame: &mut Frame, app: &App, parts: &FrameParts, now: Instant) {
    let area = frame.area();
    if let Some(notice) = view::floor(area.width, area.height) {
        let mut rows = vec![RLine::from(RSpan::raw(notice))];
        if area.height >= view::MIN_CHROME {
            rows.push(RLine::from(RSpan::styled(FLOOR_QUIT, palette::style(Style::Dim))));
        }
        frame.render_widget(Paragraph::new(Text::from(rows)), area);
        return;
    }
    let mode = parts.sidebar.as_ref().map_or(SidebarMode::Hidden, |(mode, _)| *mode);
    let Some(layout) = geometry(area, mode) else {
        return;
    };
    let header = header_row(app, layout.header.width);
    frame.render_widget(Paragraph::new(header), layout.header);
    let mut plan = view::Plan::new_full(app, layout.transcript.width, layout.transcript.height, now);
    if !parts.following {
        plan.hide_live();
    }
    let title = prompt_title(app);
    view::draw_plan_in(frame, layout.transcript, app, plan, &parts.tail, Some(&title));
    if let (Some(rect), Some((mode, rows))) = (layout.sidebar, parts.sidebar.as_ref()) {
        sidebar_rows(frame, rect, *mode, rows);
    }
    let footer = footer_row(layout.footer.width, &parts.footer);
    frame.render_widget(Paragraph::new(footer), layout.footer);
}