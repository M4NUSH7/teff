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
use super::block::{FooterState, NoteTone};
use super::parts as shared;
use super::space::{self, Size};
use super::theme::Token;
use super::view::{self, Plan};
use super::{complete, home, orb, palette, prompt_box, select};
use crate::transcript::Style;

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
    let size = size_of(body);
    // the notice takes the place of the foot row and wraps over the rows it needs
    let notice_rows = notice_line(app, now)
        .map_or(1, |(text, _)| shared::wrap_at(&text, shared::text_width(usize::from(body.width))).len().max(1));
    let notice_rows = u16::try_from(notice_rows).unwrap_or(u16::MAX);
    let reserved = bottom.saturating_add(2).saturating_add(size.foot_gap()).saturating_add(notice_rows - 1);
    let plan = Plan::new_full(app, body.width, body.height, reserved, scrolled, now);
    let work = u16::try_from(working(app, body.width, now, true).len()).unwrap_or(u16::MAX);
    let mut left = body.height;
    let mut give = |h: u16| {
        let h = h.min(left);
        left -= h;
        h
    };
    let foot_h = give(notice_rows);
    let foot_gap_h = give(size.foot_gap());
    let bottom_h = give(bottom);
    let gap_h = give(1);
    let agents_h = give(plan.agents_len());
    let strip_h = give(plan.strip_len());
    let status_h = give(plan.status_len().max(work));
    let band_h = give(plan.band_len());
    let mut top = body.bottom();
    let mut take = |h: u16| {
        top -= h;
        Rect::new(body.x, top, body.width, h)
    };
    let foot = take(foot_h);
    let _foot_gap = take(foot_gap_h);
    let bottom = take(bottom_h);
    let _blank = take(gap_h);
    let agents = take(agents_h);
    let strip = take(strip_h);
    let status = take(status_h);
    let band = take(band_h);
    let transcript = Rect::new(body.x, body.y, body.width, top.saturating_sub(body.y));
    (plan, Rows { foot, bottom, agents, strip, status, band, transcript })
}

/// The size of the terminal whose rectangle inside the outer margin is `body`.
fn size_of(body: Rect) -> Size {
    Size::of(body.width + 2 * body.x, body.height + 2 * body.y)
}

/// `text` with a capital first letter.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// The working line above the prompt in `width` columns: one row, or more when the detail wraps.
fn working(app: &App, width: u16, now: Instant, hint: bool) -> Vec<RLine<'static>> {
    let Some(turn) = app.turn.as_ref().filter(|_| app.asking.is_none() && app.approvals.is_empty()) else {
        return Vec::new();
    };
    let ctx = shared::Ctx::now();
    let width = usize::from(width);
    let since = now.saturating_duration_since(turn.since);
    let dim = shared::style_at(Token::Dim, ctx.depth);
    let mut lead: Vec<RSpan<'static>> =
        orb::frame(since, ctx.depth).into_iter().map(|s| RSpan::styled(s.text, palette::style_at(s.style, ctx.depth))).collect();
    lead.push(RSpan::raw(" ".repeat(usize::from(space::TEXT).saturating_sub(orb::WIDTH))));
    let phase = capitalised(&turn.phase);
    let column = usize::from(space::TEXT) + view::width_of(&phase) + 1;
    lead.push(RSpan::styled(phase, palette::style_at(Style::Phase, ctx.depth)));
    let room = width.saturating_sub(column + usize::from(space::GAP_R)).max(1);
    let detail = if turn.detail.is_empty() { Vec::new() } else { shared::wrap_at(&turn.detail, room) };
    let mut rows: Vec<Vec<RSpan<'static>>> = Vec::new();
    for (i, text) in detail.into_iter().enumerate() {
        let mut row = if i == 0 { std::mem::take(&mut lead) } else { vec![RSpan::raw(" ".repeat(column))] };
        if i == 0 {
            row.push(RSpan::raw(" "));
        }
        row.push(RSpan::styled(text, dim));
        rows.push(row);
    }
    if rows.is_empty() {
        rows.push(lead);
    }
    let last = rows.len() - 1;
    let time = view::elapsed(since);
    let used = shared::spans_width(&rows[last]);
    let gap = usize::from(space::CELL);
    if used + gap + view::width_of(&time) + usize::from(space::GAP_R) <= width {
        rows[last].push(RSpan::raw(" ".repeat(gap)));
        rows[last].push(RSpan::styled(time, dim));
        let words = if app.stop_hint(now) { "ctrl+c stops the answer" } else { "ctrl+c to stop" };
        let used = shared::spans_width(&rows[last]);
        if let Some(at) = space::work_hint_at(width, used, view::width_of(words)).filter(|_| hint && last == 0) {
            rows[last].push(RSpan::raw(" ".repeat(at - used)));
            rows[last].push(RSpan::styled(words, dim));
        }
    }
    rows.into_iter().map(RLine::from).collect()
}

/// The foot row: the bar of find or copy when one is open, else the prompt's own row from the text column.
fn draw_foot(frame: &mut Frame, app: &App, parts: &FrameParts, rect: Rect) {
    if rect.height == 0 {
        return;
    }
    let row = match &parts.footer {
        FooterState::Custom(row) => cut(row.clone(), usize::from(rect.width)),
        FooterState::Keys => {
            let tw = u16::try_from(shared::text_width(usize::from(rect.width))).unwrap_or(u16::MAX);
            let mut spans = vec![RSpan::raw(" ".repeat(usize::from(space::FOOT_X)))];
            spans.extend(prompt_box::foot_row(app, tw).spans);
            RLine::from(spans)
        }
    };
    frame.render_widget(Paragraph::new(row), rect);
}

/// The colour of the tone of a short answer.
fn tone_token(tone: NoteTone) -> Token {
    match tone {
        NoteTone::Ok => Token::Ok,
        NoteTone::Warn | NoteTone::Wait => Token::Warn,
        NoteTone::Err => Token::Err,
        NoteTone::Run => Token::Agent,
        NoteTone::Info => Token::Dim,
    }
}

/// The notice for the row under the prompt: the quit notice, then the answer of a command, then the other notes.
fn notice_line(app: &App, now: Instant) -> Option<(String, Token)> {
    if let Some(quit) = app.notice(now) {
        return Some((quit.to_owned(), Token::Warn));
    }
    if let Some((text, tone)) = app.notice_of(now) {
        return Some((text, tone_token(tone)));
    }
    view::notice(app, now).map(|text| (text, Token::Dim))
}

/// The notice from the text column of the prompt, in the place of the foot row; it wraps and is never cut.
fn draw_notice(frame: &mut Frame, foot: Rect, floor: u16, text: &str, token: Token) {
    let tw = shared::text_width(usize::from(foot.width));
    let width = u16::try_from(tw).unwrap_or(u16::MAX);
    for (i, row) in shared::wrap_at(text, tw).into_iter().enumerate() {
        let y = foot.y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
        if y >= floor {
            break;
        }
        let at = Rect::new(foot.x + space::FOOT_X, y, width, 1);
        frame.render_widget(Paragraph::new(RLine::from(RSpan::styled(row, shared::style(token)))), at);
    }
}

/// Blanks a wide character cut in two by the panel's left edge, so the cell beside the panel is whole.
fn blank_cut(frame: &mut Frame, area: Rect) {
    let Some(panel_bg) = palette::surface(Token::Panel) else {
        return;
    };
    let buf = frame.buffer_mut();
    let mut found: Option<Rect> = None;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if buf[(x, y)].bg == panel_bg {
                let cell = Rect::new(x, y, 1, 1);
                found = Some(found.map_or(cell, |r| r.union(cell)));
            }
        }
    }
    let Some(panel) = found else {
        return;
    };
    let Some(x) = panel.x.checked_sub(1) else {
        return;
    };
    for y in panel.top()..panel.bottom() {
        let symbol = buf[(x, y)].symbol().to_owned();
        if RSpan::raw(symbol).width() > 1 {
            let cell = &buf[(x, y)];
            let style = RStyle::default().fg(cell.fg).bg(cell.bg).add_modifier(cell.modifier);
            buf.set_stringn(x, y, " ", 1, style);
        }
    }
}

// [SOT:tui:full-redraw] the whole frame behind a menu is drawn again and its cut edge made whole
/// The menu, or else the stats screen, over `area`.
fn draw_overlays(frame: &mut Frame, app: &App, area: Rect) {
    if let Some(menu) = &app.menu {
        select::draw(frame, area, menu, &app.select);
    } else if let Some(stats) = &app.stats {
        select::draw_stats(frame, area, stats);
    } else {
        return;
    }
    blank_cut(frame, area);
}

/// The `/` list over the rows above `prompt` down from `top`, as wide as the prompt; it moves nothing.
fn draw_list(frame: &mut Frame, app: &App, prompt: Rect, top: u16) {
    if app.menu.is_some() || app.stats.is_some() || app.question().is_some() {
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
    let size = Size::of(area.width, area.height);
    let home_bottom = bottom_height(app, &parts.activity, size.home_w(), area.height);
    let first = if parts.home && !parts.activity.open { home::layout(body, home_bottom) } else { None };
    let bottom = bottom_height(app, &parts.activity, body.width, area.height);
    if let Some(layout) = first {
        home::draw(frame, app, &layout);
        prompt_box::draw(frame, layout.prompt, app, now);
        // the notice takes the place of the foot row
        match notice_line(app, now).filter(|_| layout.foot.height > 0 && matches!(parts.footer, FooterState::Keys)) {
            Some((text, token)) => draw_notice(frame, layout.foot, body.bottom(), &text, token),
            None => draw_foot(frame, app, parts, layout.foot),
        }
        draw_list(frame, app, layout.prompt, body.y);
        draw_overlays(frame, app, area);
        return;
    }
    let (plan, rows) = arrange(app, body, bottom, parts.scrolled, now);
    let Plan { popup, strip, agents, live, .. } = plan;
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
        let below = parts.below > 0 && app.question().is_none();
        let mut lines = working(app, rows.status.width, now, !below);
        if below {
            let right = vec![RSpan::styled(format!("{} rows below \u{b7} ctrl+end to follow", parts.below), shared::style(Token::Dim))];
            let left = lines.first().map(|l| l.spans.clone()).unwrap_or_default();
            let row = RLine::from(shared::spread(left, right, usize::from(rows.status.width)));
            match lines.first_mut() {
                Some(first) => *first = row,
                None => lines.push(row),
            }
        }
        frame.render_widget(Paragraph::new(Text::from(lines)), rows.status);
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
    match notice_line(app, now).filter(|_| rows.foot.height > 0 && matches!(parts.footer, FooterState::Keys)) {
        Some((text, token)) => draw_notice(frame, rows.foot, body.bottom(), &text, token),
        None => draw_foot(frame, app, parts, rows.foot),
    }
    if !banded && !parts.activity.open {
        draw_list(frame, app, rows.bottom, body.y);
    }
    draw_overlays(frame, app, area);
}
