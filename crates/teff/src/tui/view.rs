//! Drawing (ADR 0007, ADR 0008): the live area, the working indicator, the input box in a
//! `primary` frame, the mode line with `ctx`, `cache` and `$` at its right, and the active agents
//! one per line.

use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::{Block, BorderType, Paragraph};
use teff_core::protocol::PermissionMode;

use super::app::App;
use super::menu::MAX_MENU;
use super::{blocks, complete, menu_editor, orb, palette, phrases, prompt, shell_mode, stats_view, strip, theme};
use crate::transcript::{Line, Span, Style, diff_spans, role_label};

/// Rows the live area may take.
pub const MAX_LIVE: u16 = 8;
/// Rows a clipped diff shows in the live area.
pub const MAX_DIFF: u16 = 16;
/// Rows the input may take inside its frame.
pub const MAX_INPUT: u16 = 6;
/// Rows the input may take inside its frame on a terminal of fewer than `SHORT_ROWS` rows.
pub const MAX_INPUT_SHORT: u16 = 3;
/// Terminal rows below which the input is clipped to `MAX_INPUT_SHORT` rows.
const SHORT_ROWS: u16 = 24;
/// Rows the `/` list may take, header and `+N more` rows included, on a compact terminal.
pub const MAX_LIST_COMPACT: u16 = 6;
// [SOT:layout:floor] the smallest terminal the layout is drawn for
/// Columns below which only the size notice is drawn.
pub const MIN_WIDTH: u16 = 60;
/// Rows below which only the size notice is drawn.
pub const MIN_ROWS: u16 = 15;
/// The second line of the size notice.
const FLOOR_QUIT: &str = "Ctrl+C quits";
/// The frame's rows around the input.
pub const FRAME: u16 = 2;
/// Columns the frame takes around the input: border and one space each side.
const FRAME_COLS: u16 = 4;
/// The prompt marker.
pub const MARKER: &str = "\u{203a} ";
/// The hint after the mode.
const MODE_HINT: &str = " \u{b7} shift+tab to cycle";

/// The size notice for a terminal below `MIN_WIDTH` x `MIN_ROWS`; `None` when the layout fits.
pub fn floor(width: u16, rows: u16) -> Option<String> {
    (width < MIN_WIDTH || rows < MIN_ROWS)
        .then(|| format!("Terminal too small: {width}x{rows}, needs {MIN_WIDTH}x{MIN_ROWS}"))
}

// [SOT:layout:density] comfortable from 100x30, compact above the floor and below that
/// How much the layout gives up on a terminal that is usable but not roomy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    Comfortable,
    Compact,
}

impl Density {
    /// Comfortable at 100 columns and 30 rows or more, compact otherwise.
    pub fn of(width: u16, rows: u16) -> Self {
        if width >= 100 && rows >= 30 {
            Density::Comfortable
        } else {
            Density::Compact
        }
    }
}

pub(super) fn width_of(text: &str) -> usize {
    RSpan::raw(text).width()
}

fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width_of(&s.text)).sum()
}

/// `840`, `1.2k`, `36k`.
pub fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..10_000 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{}k", n / 1000),
    }
}

/// The working indicator while a turn runs (ADR 0008 A.1):
/// ` {orb} {phase} {detail} · {phrase}… · {elapsed} · ↓ {tokens} tokens`; `None` when idle.
pub fn indicator(app: &App, width: usize, now: Instant) -> Option<Vec<Span>> {
    let turn = app.turn.as_ref()?;
    let t = now.saturating_duration_since(turn.since);
    let mut spans = vec![Span::plain(" ")];
    spans.extend(orb::frame(t, theme::depth()));
    spans.push(Span::plain(" "));
    spans.push(Span::new(turn.phase.clone(), Style::Phase));
    if !turn.detail.is_empty() {
        spans.push(Span::new(format!(" {}", turn.detail), Style::Dim));
    }
    spans.push(Span::new(
        format!(
            " \u{b7} {}\u{2026} \u{b7} {} \u{b7} \u{2193} {} tokens",
            phrases::at(turn.seed, t),
            elapsed(t),
            tokens(app.turn_tokens())
        ),
        Style::Dim,
    ));
    Some(clip(spans, width))
}

/// `4s`, `2m 14s`, `1h 3m`.
pub fn elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{}h {}m", s / 3600, s % 3600 / 60)
    }
}

/// The style of a permission mode: manual `ok`, auto `warn`, yolo black on `err`.
pub fn mode_style(mode: PermissionMode) -> Style {
    match mode {
        PermissionMode::Manual => Style::ModeManual,
        PermissionMode::Auto => Style::ModeAuto,
        PermissionMode::Yolo => Style::ModeYolo,
    }
}

/// `ctx 31% · cache 88% · $0.42`, labels dim.
/// What the right side of the mode line shows; narrow terminals drop the role, then the
/// model, then `sub`, then all of it.
#[derive(Clone, Copy)]
struct Fields {
    role: bool,
    model: bool,
    sub: bool,
}

/// `{role} {model} · ctx 31% · cache 88% · $0.42 · sub 1/3`: labels dim, values plain; the
/// role only when it is not the orchestrator, `sub` only while a subagent runs.
fn usage_spans(app: &App, f: Fields) -> Vec<Span> {
    let t = &app.totals();
    let mut fields: Vec<Vec<Span>> = Vec::new();
    if f.model {
        let mut model = Vec::new();
        // a focused agent's name stands where the role is
        let role = match &app.focus {
            Some(focus) => focus.agent.0.as_str(),
            None => role_label(app.role),
        };
        if f.role && !role.is_empty() {
            model.push(Span::new(format!("{role} "), Style::Dim));
        }
        model.push(Span::plain(app.model_name()));
        fields.push(model);
    }
    for note in app.notes.values() {
        fields.push(vec![Span::new(note.clone(), Style::Dim)]);
    }
    fields.push(vec![
        Span::new("ctx ", Style::Dim),
        Span::plain(format!("{}%", t.context_percent())),
    ]);
    fields.push(vec![
        Span::new("cache ", Style::Dim),
        Span::plain(format!("{}%", t.cache_percent())),
    ]);
    fields.push(vec![Span::plain(format!("${:.2}", t.cost_usd))]);
    if f.sub && app.subagents_running > 0 {
        fields.push(vec![
            Span::new("sub ", Style::Dim),
            Span::plain(format!("{}/{}", app.subagents_running, app.subagents_max)),
        ]);
    }
    let mut out = Vec::new();
    for (i, field) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(Span::new(" \u{b7} ", Style::Dim));
        }
        out.extend(field);
    }
    out
}

/// The line under the input: `● manual · shift+tab to cycle` at the left and, right-aligned,
/// the active role and model, `ctx`, `cache`, `$` and `sub` (the fields of the old status
/// bar). When it does not fit the hint goes first, then the role, the model, `sub`, and last
/// the whole right side.
pub fn mode_line(app: &App, width: usize) -> Vec<Span> {
    let mode = vec![
        Span::plain(" "),
        Span::new(
            format!("\u{25cf} {}", app.mode.as_str()),
            mode_style(app.mode),
        ),
    ];
    let hint = Span::new(MODE_HINT, Style::Dim);
    let (mw, hw) = (spans_width(&mode), width_of(MODE_HINT));
    let all = |role, model, sub| Fields { role, model, sub };
    // richest first: the hint, then the role, the model and `sub` give way
    let tries = [
        (true, all(true, true, true)),
        (false, all(true, true, true)),
        (false, all(false, true, true)),
        (false, all(false, false, true)),
        (false, all(false, false, false)),
    ];
    for (with_hint, fields) in tries {
        let right = usage_spans(app, fields);
        let lead = mw + if with_hint { hw } else { 0 };
        if lead + 2 + spans_width(&right) < width {
            let mut out = mode;
            if with_hint {
                out.push(hint);
            }
            let gap = width - (lead + spans_width(&right) + 1);
            out.push(Span::plain(" ".repeat(gap)));
            out.extend(right);
            out.push(Span::plain(" "));
            return out;
        }
    }
    let mut out = mode;
    if mw + hw <= width {
        out.push(hint);
    }
    out
}

/// Cuts a row to `width` columns, ending in `…` when anything was cut.
pub(super) fn clip(spans: Vec<Span>, width: usize) -> Vec<Span> {
    if spans_width(&spans) <= width {
        return spans;
    }
    let mut left = width.saturating_sub(1);
    let mut out = Vec::new();
    for span in spans {
        let mut piece = String::new();
        for c in span.text.chars() {
            let mut buf = [0u8; 4];
            let w = width_of(c.encode_utf8(&mut buf));
            if w > left {
                break;
            }
            left -= w;
            piece.push(c);
        }
        let cut = piece.len() < span.text.len();
        if !piece.is_empty() {
            out.push(Span::new(piece, span.style));
        }
        if cut {
            break;
        }
    }
    if width > 0 {
        out.push(Span::new("\u{2026}", Style::Dim));
    }
    out
}

/// `left` and `right` on one row of `width` columns; the left part is cut first.
pub(super) fn spread(left: Vec<Span>, right: Vec<Span>, width: usize) -> Vec<Span> {
    let rw = spans_width(&right);
    if rw + 1 >= width {
        return clip(left, width);
    }
    let mut row = clip(left, width - rw - 1);
    let gap = width - rw - spans_width(&row);
    row.push(Span::plain(" ".repeat(gap)));
    row.extend(right);
    row
}

/// One row per listed subagent: ` ◐ name  activity  elapsed`, at most four, then `+n more` and
/// the hint; nothing while no subagent is listed.
pub fn agent_rows(app: &App, width: usize, now: Instant) -> Vec<Vec<Span>> {
    let cols = u16::try_from(width).unwrap_or(u16::MAX);
    app.agents.lines(cols, now).into_iter().map(|l| l.spans).collect()
}

/// The tool calls still running: `◐ Name(target)` and how long it has run.
pub fn running_rows(app: &App, width: usize, now: Instant) -> Vec<Vec<Span>> {
    app.shown()
        .running()
        .into_iter()
        .map(|(call, mut head)| {
            if let Some(start) = app.call_started(&call) {
                head.push(Span::new(
                    format!("  {}", elapsed(now.saturating_duration_since(start))),
                    Style::Dim,
                ));
            }
            clip(head, width)
        })
        .collect()
}

fn is_space(c: char) -> bool {
    c.is_whitespace()
}

/// Splits `text` into runs of spaces and runs of other characters.
fn runs(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut prev: Option<bool> = None;
    for (i, c) in text.char_indices() {
        let space = is_space(c);
        if prev.is_some_and(|p| p != space) {
            out.push(&text[start..i]);
            start = i;
        }
        prev = Some(space);
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn push_piece(row: &mut Vec<Span>, text: &str, style: Style) {
    match row.last_mut() {
        Some(last) if last.style == style => last.text.push_str(text),
        _ => row.push(Span::new(text, style)),
    }
}

#[cfg(test)]
thread_local! {
    /// Calls of `wrap` on this thread, for the tests that count wrap work.
    static WRAPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn reset_wraps() {
    WRAPS.with(|n| n.set(0));
}

#[cfg(test)]
pub fn wraps() -> usize {
    WRAPS.with(std::cell::Cell::get)
}

/// Wraps a line to `width` columns at spaces; a word wider than a row is split. Continuation
/// rows keep the line's indent (and a list bullet's width).
pub fn wrap(spans: &[Span], width: usize) -> Vec<Vec<Span>> {
    wrap_at(spans, width).0
}

/// [`wrap`] and, for each row, the byte offset in the line's text where the row's own text
/// begins (not the indent a continuation row adds, not the blanks a break swallows).
pub fn wrap_at(spans: &[Span], width: usize) -> (Vec<Vec<Span>>, Vec<usize>) {
    #[cfg(test)]
    WRAPS.with(|n| n.set(n.get() + 1));
    let total: usize = spans_width(spans);
    if width < 4 || total <= width {
        return (vec![spans.to_vec()], vec![0]);
    }
    let text: String = spans.iter().map(|s| s.text.as_str()).collect();
    let body = text.trim_start_matches(' ');
    let mut indent = text.len() - body.len();
    if body.starts_with("- ") {
        indent += 2;
    } else if let Some(dot) = body.find(". ")
        && dot > 0
        && body[..dot].bytes().all(|b| b.is_ascii_digit())
    {
        indent += dot + 2;
    }
    let indent = indent.min(width / 2);

    let mut rows: Vec<Vec<Span>> = vec![Vec::new()];
    let mut starts = vec![0usize];
    // a row was just opened and holds no text yet
    let mut fresh = false;
    let mut col = 0;
    let mut pos = 0;
    let newline = |rows: &mut Vec<Vec<Span>>, starts: &mut Vec<usize>, col: &mut usize| {
        let mut row = Vec::new();
        if indent > 0 {
            row.push(Span::plain(" ".repeat(indent)));
        }
        rows.push(row);
        starts.push(text.len());
        *col = indent;
    };
    for span in spans {
        for run in runs(&span.text) {
            let at = pos;
            pos += run.len();
            let w = width_of(run);
            if run.chars().all(is_space) {
                if rows.len() > 1 && col == indent {
                    // the start of a continuation row: the indent is already there
                } else if col + w > width {
                    newline(&mut rows, &mut starts, &mut col);
                    fresh = true;
                } else {
                    push_piece(rows.last_mut().expect("row"), run, span.style);
                    col += w;
                }
                continue;
            }
            if col + w > width && col > indent {
                newline(&mut rows, &mut starts, &mut col);
                fresh = true;
            }
            if col + w <= width {
                if std::mem::take(&mut fresh) {
                    *starts.last_mut().expect("row") = at;
                }
                push_piece(rows.last_mut().expect("row"), run, span.style);
                col += w;
                continue;
            }
            for (i, c) in run.char_indices() {
                let mut buf = [0u8; 4];
                let s = c.encode_utf8(&mut buf);
                let cw = width_of(s);
                if col + cw > width && col > indent {
                    newline(&mut rows, &mut starts, &mut col);
                    fresh = true;
                }
                if std::mem::take(&mut fresh) {
                    *starts.last_mut().expect("row") = at + i;
                }
                push_piece(rows.last_mut().expect("row"), s, span.style);
                col += cw;
            }
        }
    }
    (rows, starts)
}

/// What is left of a wrapped line from byte offset `from` of its text on, behind `indent` blanks:
/// one logical line that wraps again at any width like the rest of the paragraph.
pub fn rest_from(spans: &[Span], from: usize, indent: usize) -> Vec<Span> {
    let mut out = Vec::new();
    if indent > 0 {
        out.push(Span::plain(" ".repeat(indent)));
    }
    let mut at = 0;
    for s in spans {
        let end = at + s.text.len();
        if end > from {
            out.push(Span::new(&s.text[from.saturating_sub(at)..], s.style));
        }
        at = end;
    }
    out
}

pub(super) fn to_rline(spans: &[Span]) -> RLine<'static> {
    RLine::from(
        spans
            .iter()
            .map(|s| RSpan::styled(s.text.clone(), palette::style(s.style)))
            .collect::<Vec<_>>(),
    )
}

/// A row without its trailing blank text: spaces that carry no background are not written to
/// the scrollback (ADR 0008 A.6).
fn trim_end(mut row: Vec<Span>) -> Vec<Span> {
    while let Some(last) = row.last_mut() {
        if palette::look(last.style).bg.is_some() {
            break;
        }
        let kept = last.text.trim_end().len();
        if kept > 0 {
            last.text.truncate(kept);
            break;
        }
        row.pop();
    }
    row
}

/// A row of an agent message: the gutter (its first `gutter` columns) on the default
/// background, the text after it on `bg`.
fn shaded(row: &[Span], gutter: usize, bg: Option<Color>) -> RLine<'static> {
    let mut out = Vec::new();
    let mut col = 0;
    for span in row {
        let style = palette::style(span.style);
        let mut text = span.text.as_str();
        if col < gutter {
            // the part of the span inside the gutter keeps the default background
            let mut cut = 0;
            for (i, c) in text.char_indices() {
                if col >= gutter {
                    break;
                }
                let mut buf = [0u8; 4];
                col += width_of(c.encode_utf8(&mut buf));
                cut = i + c.len_utf8();
            }
            out.push(RSpan::styled(text[..cut].to_owned(), style));
            text = &text[cut..];
        }
        if text.is_empty() {
            continue;
        }
        col += width_of(text);
        let style = match bg {
            Some(c) if style.bg.is_none() => style.bg(c),
            _ => style,
        };
        out.push(RSpan::styled(text.to_owned(), style));
    }
    RLine::from(out)
}

/// Wrapped rows of transcript lines, as ratatui lines: no row ends in blank padding, and an
/// agent message's text sits on the `msg.agent.bg` shade.
pub fn rows_of(lines: &[Line], width: usize) -> Vec<RLine<'static>> {
    let bg = palette::agent_bg();
    lines
        .iter()
        .flat_map(|l| {
            wrap(&l.spans, width)
                .into_iter()
                .map(move |r| match l.agent {
                    Some(gutter) => shaded(&trim_end(r), gutter, bg),
                    None => to_rline(&trim_end(r)),
                })
        })
        .collect()
}

/// The session strip as drawn: boxes black on `ok`, `warn` or `err`, the box after the `\u{203a}` marker bold.
fn strip_row(app: &App, width: u16) -> Option<RLine<'static>> {
    let line = strip::line_with(&app.orchestrators, app.current_orchestrator.as_ref()?, width, std::time::SystemTime::now(), &app.agents.peers())?;
    let mut bold = false;
    let spans: Vec<RSpan<'static>> = line
        .spans
        .iter()
        .map(|s| {
            let mut style = match s.style {
                Style::ModeManual | Style::ModeAuto | Style::ModeYolo => palette::strip_box(s.style),
                other => palette::style(other),
            };
            if bold && s.text.trim() != "" {
                style = style.add_modifier(Modifier::BOLD);
            }
            bold = s.text == strip::CURRENT;
            RSpan::styled(s.text.clone(), style)
        })
        .collect();
    Some(RLine::from(spans))
}

/// Rows a list in the live area has room for on a terminal of `rows` rows, given the rows of the
/// chrome without the popup: what the chrome and one row of margin leave (ADR 0008 A.8).
fn room_for(chrome: u16, rows: u16) -> u16 {
    rows.saturating_sub(chrome + 1).max(1)
}

/// [`room_for`] for the chrome of `app`.
#[cfg(test)]
pub fn room(app: &App, width: u16, rows: u16, now: Instant) -> u16 {
    room_for(Plan::new(app, width, rows, now).chrome_height(), rows)
}

/// Rows the `/` list may take: what fits, and at most `MAX_LIST_COMPACT` on a compact terminal.
fn list_room(room: u16, density: Density) -> u16 {
    match density {
        Density::Comfortable => room,
        Density::Compact => room.min(MAX_LIST_COMPACT),
    }
}

/// The `/` completion rows, when the input is a command being typed: as many as fit in `room` rows.
fn completion(app: &App, room: u16) -> Vec<RLine<'static>> {
    complete::lines(&app.commands, &app.input.text(), app.complete_sel, usize::from(room))
}

/// The popup above the input: an approval, a notice, a menu, stats, a diff or the `/` list. The full
/// screen draws a question, a menu and the stats screen elsewhere, so `full` leaves them out.
fn popup_rows(app: &App, width: usize, room: u16, density: Density, now: Instant, full: bool) -> Option<Vec<RLine<'static>>> {
    if full && !app.approvals.is_empty() {
        return None;
    }
    if let Some(a) = app.approvals.front() {
        let mut rows = wrap(
            &[Span::plain(prompt::ask_text(&a.action, &a.reason))],
            width,
        );
        rows.truncate(usize::from(MAX_LIVE) - 1);
        let keys = prompt::ask_keys(app.approvals.len() - 1);
        rows.push(vec![Span::new(keys, Style::Primary)]);
        return Some(rows.iter().map(|r| to_rline(r)).collect());
    }
    // the full screen shows the notice in the place of the foot row
    if let Some(notice) = notice(app, now).filter(|_| !full) {
        return Some(vec![RLine::from(RSpan::styled(
            notice,
            palette::style(Style::Dim),
        ))]);
    }
    if let Some(menu) = app.menu.as_ref().filter(|_| !full) {
        return Some(menu.lines(width, usize::from(room.min(MAX_MENU))));
    }
    if let Some(stats) = app.stats.as_ref().filter(|_| !full) {
        return Some(stats_view::window(stats, width as u16, usize::from(room)));
    }
    if let Some(diff) = app.diff.as_ref().filter(|_| app.input.is_empty()) {
        return Some(
            diff.lines()
                .iter()
                .take(usize::from(MAX_DIFF))
                .map(|row| to_rline(&diff_spans(row)))
                .collect(),
        );
    }
    // the full screen draws the `/` list over its rows (`complete::lines_full`)
    if full {
        return None;
    }
    let hits = completion(app, list_room(room, density));
    (!hits.is_empty()).then_some(hits)
}

/// The live rows of the stream: running tool calls, then the newest open text; at most `MAX_LIVE`.
fn stream_live(app: &App, width: usize, now: Instant) -> Vec<RLine<'static>> {
    let mut rows = running_rows(app, width, now);
    rows.truncate(usize::from(MAX_LIVE));
    let mut live_rows = Vec::new();
    if let Some(line) = app.shown().open_line() {
        live_rows.extend(wrap(&line.spans, width));
    } else if let Some(live) = app.shown().live() {
        for l in live.split('\n') {
            live_rows.extend(wrap(&[Span::plain(l)], width));
        }
    }
    let room = usize::from(MAX_LIVE).saturating_sub(rows.len());
    let skip = live_rows.len().saturating_sub(room);
    rows.extend_from_slice(&live_rows[skip..]);
    rows.iter().map(|r| to_rline(r)).collect()
}

/// The one notice line: the quit prompt, the last attach error, else the answer to a save whose menu has closed.
pub(super) fn notice(app: &App, now: Instant) -> Option<String> {
    app.notice(now)
        .or_else(|| app.attach_notice(now))
        .or_else(|| app.closed_menu_note())
        .map(str::to_owned)
}

/// The attachment lines above the text inside the input frame, at most [`MAX_INPUT`].
fn attachment_lines(app: &App) -> Vec<String> {
    app.input
        .attachments()
        .iter()
        .take(usize::from(MAX_INPUT))
        .map(|a| a.line())
        .collect()
}

/// Rows the live area may take: more for a menu, and for the `/` list what the terminal has
/// room for.
fn live_cap(app: &App, room: u16, density: Density, now: Instant, full: bool) -> u16 {
    if app.menu.is_some() && !full {
        MAX_MENU
    } else if app.stats.is_some() && !full {
        room
    } else if app.diff.is_some() && app.input.is_empty() {
        MAX_DIFF
    } else if !full
        && app.approvals.is_empty()
        && notice(app, now).is_none()
        && !complete::matches(&app.commands, &app.input.text()).is_empty()
    {
        list_room(room, density)
    } else {
        MAX_LIVE
    }
}

/// The prompt marker: `› `, and `› {agent} ` while an agent is focused.
fn marker(app: &App) -> String {
    match &app.focus {
        Some(f) => format!("{MARKER}{} ", f.agent.0),
        None => MARKER.to_owned(),
    }
}

/// Columns the marker takes of the `cols` the input row has; the text keeps at least half.
fn gutter(app: &App, cols: u16) -> u16 {
    let w = u16::try_from(width_of(&marker(app))).unwrap_or(u16::MAX);
    w.min((cols / 2).max(2))
}

/// Rows of the input inside its frame: one line for a menu's prompt; the text takes at most
/// `MAX_INPUT` rows, `MAX_INPUT_SHORT` on a terminal of fewer than `SHORT_ROWS` rows.
fn input_rows(app: &App, width: u16, rows: u16) -> u16 {
    if app.menu.is_some() || app.stats.is_some() {
        1
    } else {
        let cols = width.saturating_sub(FRAME_COLS);
        let text = app
            .input
            .rows(cols.saturating_sub(gutter(app, cols)))
            .min(if rows < SHORT_ROWS { MAX_INPUT_SHORT } else { MAX_INPUT });
        text + attachment_lines(app).len() as u16
    }
}

/// Rows the chrome needs at least: the input box with one text row, and the mode line.
pub const MIN_CHROME: u16 = FRAME + 1 + 1;

/// What `draw` lays out for a terminal of `rows` rows, built once per draw and shared with the
/// screen's spill: the popup, then the chrome (indicator, strip, input box, mode line, agents)
/// under the stream area, and the live rows of the stream.
pub struct Plan {
    pub(super) popup: Option<Vec<RLine<'static>>>,
    pub(super) indicator: Option<Vec<Span>>,
    pub(super) strip: Option<RLine<'static>>,
    /// The status row shows: the indicator, or the rows below a scrolled-up window.
    status: bool,
    box_h: u16,
    pub(super) agents: Vec<Vec<Span>>,
    /// The live rows of the stream: none while a popup is open.
    pub(super) live: Vec<RLine<'static>>,
    rows: u16,
    /// The mode line under the input; the full frame moves its figures elsewhere.
    mode_row: bool,
}

/// Which screen a plan is made for.
#[derive(Clone, Copy)]
enum Kind {
    Inline,
    /// The full screen: `reserved` rows are the prompt or panel, the foot row and the blank row.
    Full { reserved: u16, scrolled: bool },
}

impl Plan {
    pub fn new(app: &App, width: u16, rows: u16, now: Instant) -> Self {
        Self::build(app, width, rows, now, Kind::Inline)
    }

    /// The chrome of the full screen for a body of `rows` rows: the notice or diff band, the status row,
    /// the strip and the agent rows; `reserved` rows are held for the prompt or panel, the foot row and
    /// the blank row, and a scrolled-up window keeps its status row. No menu, stats or question here.
    pub fn new_full(app: &App, width: u16, rows: u16, reserved: u16, scrolled: bool, now: Instant) -> Self {
        Self::build(app, width, rows, now, Kind::Full { reserved, scrolled })
    }

    fn build(app: &App, width: u16, rows: u16, now: Instant, kind: Kind) -> Self {
        let w = usize::from(width);
        let (box_h, mode_row, full, scrolled) = match kind {
            Kind::Inline => (input_rows(app, width, rows) + FRAME, true, false, false),
            Kind::Full { reserved, scrolled } => (reserved, false, true, scrolled),
        };
        // a question takes the status row's place in the full screen
        let asking = full && !app.approvals.is_empty();
        let indicator = if asking { None } else { indicator(app, w, now) };
        let mut plan = Plan {
            popup: None,
            status: indicator.is_some() || (scrolled && !asking),
            indicator,
            strip: strip_row(app, width),
            box_h,
            agents: agent_rows(app, w, now),
            live: Vec::new(),
            rows,
            mode_row,
        };
        let room = room_for(plan.chrome_height(), rows);
        let density = Density::of(width, rows);
        plan.popup = popup_rows(app, w, room, density, now, full);
        if let Some(p) = &mut plan.popup {
            p.truncate(usize::from(live_cap(app, room, density, now, full)));
        }
        if plan.popup.is_none() {
            plan.live = if full {
                blocks::live_rows(app, width, now, usize::from(MAX_LIVE))
            } else {
                stream_live(app, w, now)
            };
        }
        plan
    }

    /// Every row the chrome takes but the popup: indicator, strip, input box, mode line, agents.
    pub fn chrome_height(&self) -> u16 {
        let rows = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        u16::from(self.status)
            + u16::from(self.strip.is_some())
            + self.box_h
            + u16::from(self.mode_row)
            + rows(self.agents.len())
    }

    /// Rows of the agent list.
    pub fn agents_len(&self) -> u16 {
        u16::try_from(self.agents.len()).unwrap_or(u16::MAX)
    }

    /// One row when the session strip shows, else none.
    pub fn strip_len(&self) -> u16 {
        u16::from(self.strip.is_some())
    }

    /// One row when the status row shows, else none.
    pub fn status_len(&self) -> u16 {
        u16::from(self.status)
    }

    /// Rows of the notice, diff or `/` list band.
    pub fn band_len(&self) -> u16 {
        u16::try_from(self.popup.as_ref().map_or(0, Vec::len)).unwrap_or(u16::MAX)
    }

    /// Rows the stream area has at its largest (no popup open): the terminal's rows less the chrome.
    pub fn stream_room(&self) -> usize {
        usize::from(self.rows.saturating_sub(self.chrome_height().max(MIN_CHROME)))
    }

    /// Live rows the stream shows below the tail.
    pub fn live_len(&self) -> usize {
        self.live.len()
    }
}

/// The rows the chrome takes on a terminal of `rows` rows, the popup included.
#[cfg(test)]
pub fn height(app: &App, width: u16, rows: u16, now: Instant) -> u16 {
    let plan = Plan::new(app, width, rows, now);
    plan.chrome_height() + u16::try_from(plan.popup.as_ref().map_or(0, Vec::len)).unwrap_or(u16::MAX)
}

/// What sits above the input on a terminal of `rows` rows: the popup, else the live stream rows.
#[cfg(test)]
pub fn live_rows(app: &App, width: usize, rows: u16, now: Instant) -> Vec<RLine<'static>> {
    let plan = Plan::new(app, u16::try_from(width).unwrap_or(u16::MAX), rows, now);
    plan.popup.unwrap_or(plan.live)
}

/// The prompt marker, the attachments and the text of the input inside `inner`, or a menu's prompt.
fn render_input(frame: &mut Frame, app: &App, inner: Rect) {
    if let Some(menu) = &app.menu {
        if let Some(line) = menu_editor::input_row(menu) {
            frame.render_widget(Paragraph::new(line), inner);
        }
    } else if app.stats.is_none() && inner.height > 0 && inner.width > gutter(app, inner.width) {
        let g = gutter(app, inner.width);
        let attached = attachment_lines(app);
        let above = (attached.len() as u16).min(inner.height.saturating_sub(1));
        if above > 0 {
            let rows: Vec<RLine<'static>> = attached
                .into_iter()
                .take(usize::from(above))
                .map(|l| RLine::from(RSpan::styled(l, palette::style(Style::Dim))))
                .collect();
            let lines = Rect::new(inner.x + g, inner.y, inner.width - g, above);
            frame.render_widget(Paragraph::new(Text::from(rows)), lines);
        }
        let inner = Rect::new(
            inner.x,
            inner.y + above,
            inner.width,
            inner.height - above,
        );
        let gutter_area = Rect::new(inner.x, inner.y, g, 1);
        let look = shell_mode::look(app);
        frame.render_widget(
            Paragraph::new(RLine::from(RSpan::styled(
                look.marker_text.unwrap_or_else(|| marker(app)),
                palette::style(look.marker),
            ))),
            gutter_area,
        );
        let text = Rect::new(inner.x + g, inner.y, inner.width - g, inner.height);
        frame.render_widget(app.input.widget(), text);
    }
}

/// Draws the full-height screen: the chrome from the last row up (input box and rows below it,
/// popup above), the stream (`tail`, live rows) from the first row down (ADR 0039).
#[cfg(test)]
pub fn draw(frame: &mut Frame, app: &App, tail: &[RLine<'static>], rows: u16, now: Instant) {
    let plan = Plan::new(app, frame.area().width, rows, now);
    draw_plan(frame, app, plan, tail);
}

/// [`draw`] with the layout already planned.
pub fn draw_plan(frame: &mut Frame, app: &App, plan: Plan, tail: &[RLine<'static>]) {
    let area = frame.area();
    if let Some(notice) = floor(area.width, area.height) {
        // below the floor only the notice: the size on row 1, the quit key dim on row 2 (from 4 rows), nothing wrapped
        let mut rows = vec![RLine::from(RSpan::raw(notice))];
        if area.height >= MIN_CHROME {
            rows.push(RLine::from(RSpan::styled(FLOOR_QUIT, palette::style(Style::Dim))));
        }
        frame.render_widget(Paragraph::new(Text::from(rows)), area);
        return;
    }
    draw_plan_in(frame, area, app, plan, tail, None);
}

/// [`draw_plan`] over `area` instead of the whole frame, with no size notice; the input frame is
/// titled `title` unless the shell look gives it a label.
pub fn draw_plan_in(frame: &mut Frame, area: Rect, app: &App, plan: Plan, tail: &[RLine<'static>], title: Option<&str>) {
    let Plan { popup, indicator, strip, box_h, agents, live, mode_row, .. } = plan;

    // a short terminal clips the popup, the indicator, the strip, the agents rows and the mode line
    // before the input box, which keeps its frame and at least one text row
    let mut left = area.height;
    let mut give = |h: u16| {
        let h = h.min(left);
        left -= h;
        h
    };
    let box_h = give(box_h);
    let mode_h = give(u16::from(mode_row));
    let agents_h = give(agents.len() as u16);
    let strip_h = give(u16::from(strip.is_some()));
    let indicator_h = give(u16::from(indicator.is_some()));
    let popup_h = give(popup.as_ref().map_or(0, |p| p.len() as u16));
    let mut top = area.bottom();
    let mut take = |h: u16| {
        top -= h;
        Rect::new(area.x, top, area.width, h)
    };
    let agents_area = take(agents_h);
    let mode_area = take(mode_h);
    let box_area = take(box_h);
    let strip_area = take(strip_h);
    let indicator_area = take(indicator_h);
    let popup_area = take(popup_h);
    let stream_h = top.saturating_sub(area.y);
    let width = usize::from(area.width);

    if stream_h > 0 {
        // [SOT:layout:top] the stream fills from its first row down; the gap sits above the popup and the chrome
        let all = tail.len() + live.len();
        let shown = all.min(usize::from(stream_h));
        if shown > 0 {
            let rows: Vec<RLine<'static>> = tail.iter().chain(live.iter()).skip(all - shown).cloned().collect();
            let at = Rect::new(area.x, area.y, area.width, shown as u16);
            frame.render_widget(Paragraph::new(Text::from(rows)), at);
        }
    }
    if let Some(popup) = popup.filter(|_| popup_area.height > 0) {
        frame.render_widget(Paragraph::new(Text::from(popup)), popup_area);
    }
    if let Some(spans) = &indicator {
        frame.render_widget(Paragraph::new(to_rline(spans)), indicator_area);
    }
    if let Some(row) = strip.filter(|_| strip_area.height > 0) {
        frame.render_widget(Paragraph::new(row), strip_area);
    }
    let look = shell_mode::look(app);
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(palette::style(look.border));
    if let Some(label) = look.label {
        block = block.title(label);
    } else if let Some(title) = title {
        block = block.title(title.to_owned());
    }
    let inner = block.inner(box_area);
    frame.render_widget(block, box_area);
    // one space inside the frame on each side
    let inner = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    render_input(frame, app, inner);
    if mode_row {
        frame.render_widget(Paragraph::new(to_rline(&mode_line(app, width))), mode_area);
    }
    if agents_area.height > 0 {
        let rows: Vec<RLine<'static>> = agents.iter().map(|r| to_rline(r)).collect();
        frame.render_widget(Paragraph::new(Text::from(rows)), agents_area);
    }
}
