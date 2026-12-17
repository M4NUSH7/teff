//! The full frame: the outer margin, the transcript and the chrome from the bottom up, then the overlays (43-02, 50).

#![allow(dead_code, reason = "the screen loop of phase 43 draws through this frame from 04")]

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style as RStyle;
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::{Clear, Paragraph};

use super::activity::{self, ActivityState};
use super::app::App;
use super::block::FooterState;
use super::theme::Token;
use super::view::{self, Plan};
use super::{complete, home, palette, prompt_box, select};
use crate::transcript::{Span, Style};

/// Columns of the outer margin from `NARROW_BELOW` columns.
const MARGIN_COLS: u16 = 2;
/// Columns of the outer margin under `NARROW_BELOW` columns.
const MARGIN_COLS_NARROW: u16 = 1;
/// Columns under which the outer margin is one column.
const NARROW_BELOW: u16 = 100;
/// Rows from which the outer margin has a blank row above and below.
const MARGIN_ROWS_FROM: u16 = 24;
const FLOOR_QUIT: &str = "Ctrl+C quits";

/// The rectangle the frame draws in, inside the outer margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub body: Rect,
}

/// The rects of the full screen from the bottom up: the foot row, the prompt or panel, then the rows
/// above the blank row, and what is left for the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rows {
    pub foot: Rect,
    pub bottom: Rect,
    pub agents: Rect,
    pub strip: Rect,
    pub status: Rect,
    pub band: Rect,
    pub transcript: Rect,
}

/// What one draw of the frame shows, besides the app.
#[derive(Clone, Debug)]
pub struct FrameParts {
    /// The visible window of the store's rows.
    pub tail: Vec<RLine<'static>>,
    /// False while the window is scrolled away from the end: the live rows are not drawn.
    pub following: bool,
    /// The layout keeps its status row for a scrolled-up window.
    pub scrolled: bool,
    /// Rows of the conversation below the window.
    pub below: usize,
    /// The first screen shows instead of the conversation.
    pub home: bool,
    /// The activity panel, which takes the prompt's place while it is open.
    pub activity: ActivityState,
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

// [SOT:tui:geometry] where the frame draws inside the outer margin; `None` below the floor
pub fn geometry(area: Rect) -> Option<Geometry> {
    if view::floor(area.width, area.height).is_some() {
        return None;
    }
    let cols = if area.width < NARROW_BELOW { MARGIN_COLS_NARROW } else { MARGIN_COLS };
    let rows = u16::from(area.height >= MARGIN_ROWS_FROM);
    let body = Rect::new(area.x + cols, area.y + rows, area.width - 2 * cols, area.height - 2 * rows);
    Some(Geometry { body })
}

/// Rows the prompt takes, or the activity panel while it is open, on a terminal of `rows` rows.
pub fn bottom_height(app: &App, activity: &ActivityState, width: u16, rows: u16) -> u16 {
    if activity.open {
        activity::height(app, activity, rows)
    } else {
        prompt_box::height(app, width, rows)
    }
}

/// The plan of the chrome and the rects of one frame inside `body`; a short terminal clips the rows
/// above the prompt first and keeps the foot row, the prompt and the blank row.
pub fn arrange(app: &App, body: Rect, bottom: u16, scrolled: bool, now: Instant) -> (Plan, Rows) {
    let plan = Plan::new_full(app, body.width, body.height, bottom.saturating_add(2), scrolled, now);
    let mut left = body.height;
    let mut give = |h: u16| {
        let h = h.min(left);
        left -= h;
        h
    };
    let foot_h = give(1);
    let bottom_h = give(bottom);
    let gap_h = give(1);
    let agents_h = give(plan.agents_len());
    let strip_h = give(plan.strip_len());
    let status_h = give(plan.status_len());
    let band_h = give(plan.band_len());
    let mut top = body.bottom();
    let mut take = |h: u16| {
        top -= h;
        Rect::new(body.x, top, body.width, h)
    };
    let foot = take(foot_h);
    let bottom = take(bottom_h);
    let _blank = take(gap_h);
    let agents = take(agents_h);
    let strip = take(strip_h);
    let status = take(status_h);
    let band = take(band_h);
    let transcript = Rect::new(body.x, body.y, body.width, top.saturating_sub(body.y));
    (plan, Rows { foot, bottom, agents, strip, status, band, transcript })
}

/// The foot row: the bar of find or copy when one is open, else the prompt's own row.
fn draw_foot(frame: &mut Frame, app: &App, parts: &FrameParts, rect: Rect) {
    if rect.height == 0 {
        return;
    }
    let row = match &parts.footer {
        FooterState::Custom(row) => cut(row.clone(), usize::from(rect.width)),
        FooterState::Keys => prompt_box::foot_row(app, rect.width),
    };
    frame.render_widget(Paragraph::new(row), rect);
}

/// The menu, or else the stats screen, over `area`.
fn draw_overlays(frame: &mut Frame, app: &App, area: Rect) {
    if let Some(menu) = &app.menu {
        select::draw(frame, area, menu, &app.select);
    } else if let Some(stats) = &app.stats {
        select::draw_stats(frame, area, stats);
    }
}

/// The `/` list over the rows above `prompt` down from `top`, as wide as the prompt; it moves nothing.
fn draw_list(frame: &mut Frame, app: &App, prompt: Rect, top: u16) {
    if app.menu.is_some() || app.stats.is_some() || !app.approvals.is_empty() {
        return;
    }
    let rows = frame.area().height;
    let list = complete::lines_full(&app.commands, &app.input.text(), app.complete_sel, prompt.width, rows);
    let h = u16::try_from(list.len()).unwrap_or(u16::MAX).min(prompt.y.saturating_sub(top));
    if h == 0 {
        return;
    }
    let at = Rect::new(prompt.x, prompt.y - h, prompt.width, h);
    frame.render_widget(Clear, at);
    frame.render_widget(Paragraph::new(Text::from(list)), at);
}

// [SOT:tui:frame] one draw of the whole screen over one buffer; keeps no state and reads no terminal
pub fn draw(frame: &mut Frame, app: &App, parts: &FrameParts, now: Instant) {
    let area = frame.area();
    if let Some(ground) = palette::surface(Token::Ground) {
        frame.buffer_mut().set_style(area, RStyle::default().bg(ground));
    }
    if let Some(notice) = view::floor(area.width, area.height) {
        let mut rows = vec![RLine::from(RSpan::raw(notice))];
        if area.height >= view::MIN_CHROME {
            rows.push(RLine::from(RSpan::styled(FLOOR_QUIT, palette::style(Style::Dim))));
        }
        frame.render_widget(Paragraph::new(Text::from(rows)), area);
        return;
    }
    let Some(geometry) = geometry(area) else {
        return;
    };
    let body = geometry.body;
    let bottom = bottom_height(app, &parts.activity, body.width, area.height);
    let first = if parts.home && !parts.activity.open { home::layout(body, bottom) } else { None };
    if let Some(layout) = first {
        home::draw(frame, app, &layout);
        if let Some(notice) = view::notice(app, now).filter(|_| layout.note.height > 0) {
            // the notice takes the place of the session count
            frame.render_widget(Clear, layout.note);
            let style = palette::style(Style::Dim);
            let style = palette::surface(Token::Ground).map_or(style, |ground| style.bg(ground));
            frame.render_widget(Paragraph::new(RLine::from(RSpan::raw(notice))).style(style), layout.note);
        }
        prompt_box::draw(frame, layout.prompt, app, now);
        draw_foot(frame, app, parts, layout.foot);
        draw_list(frame, app, layout.prompt, body.y);
        draw_overlays(frame, app, body);
        return;
    }
    let (plan, rows) = arrange(app, body, bottom, parts.scrolled, now);
    let Plan { popup, indicator, strip, agents, live, .. } = plan;
    let live = if parts.following { live } else { Vec::new() };
    let banded = popup.is_some();

    let all = parts.tail.len() + live.len();
    let shown = all.min(usize::from(rows.transcript.height));
    if shown > 0 {
        let lines: Vec<RLine<'static>> = parts.tail.iter().chain(live.iter()).skip(all - shown).cloned().collect();
        let at = Rect::new(rows.transcript.x, rows.transcript.y, rows.transcript.width, shown as u16);
        frame.render_widget(Paragraph::new(Text::from(lines)), at);
    }
    if let Some(popup) = popup.filter(|_| rows.band.height > 0) {
        frame.render_widget(Paragraph::new(Text::from(popup)), rows.band);
    }
    if rows.status.height > 0 {
        let left = indicator.unwrap_or_default();
        let spans = if parts.below > 0 && app.approvals.is_empty() {
            let right = vec![Span::new(format!("{} rows below \u{b7} ctrl+end to follow", parts.below), Style::Dim)];
            view::spread(left, right, usize::from(rows.status.width))
        } else {
            left
        };
        frame.render_widget(Paragraph::new(view::to_rline(&spans)), rows.status);
    }
    if let Some(row) = strip.filter(|_| rows.strip.height > 0) {
        frame.render_widget(Paragraph::new(row), rows.strip);
    }
    if rows.agents.height > 0 {
        let lines: Vec<RLine<'static>> = agents.iter().map(|r| view::to_rline(r)).collect();
        frame.render_widget(Paragraph::new(Text::from(lines)), rows.agents);
    }
    if rows.bottom.height > 0 {
        if parts.activity.open {
            activity::draw(frame, rows.bottom, app, &parts.activity, now);
        } else {
            prompt_box::draw(frame, rows.bottom, app, now);
        }
    }
    draw_foot(frame, app, parts, rows.foot);
    if !banded && !parts.activity.open {
        draw_list(frame, app, rows.bottom, body.y);
    }
    draw_overlays(frame, app, rows.transcript);
}
