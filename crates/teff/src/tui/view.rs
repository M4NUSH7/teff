//! Rows the full screen draws: the working indicator, wrapped transcript lines, the session strip,
//! the diff band and the active agents one per line.

use std::time::{Duration, Instant};

use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};

use super::app::App;
use super::{blocks, orb, palette, phrases, strip, theme};
use crate::transcript::{Span, Style, diff_spans};

/// Rows the live area may take.
pub const MAX_LIVE: u16 = 8;
/// Rows a clipped diff shows in the live area.
pub const MAX_DIFF: u16 = 16;
/// Rows the input may take inside its frame.
pub const MAX_INPUT: u16 = 6;
// [SOT:layout:floor] the smallest terminal the layout is drawn for
/// Columns below which only the size notice is drawn.
pub const MIN_WIDTH: u16 = 60;
/// Rows below which only the size notice is drawn.
pub const MIN_ROWS: u16 = 15;
/// The frame's rows around the input.
pub const FRAME: u16 = 2;
/// The prompt marker.
pub const MARKER: &str = "\u{203a} ";

/// The size notice for a terminal below `MIN_WIDTH` x `MIN_ROWS`; `None` when the layout fits.
pub fn floor(width: u16, rows: u16) -> Option<String> {
    (width < MIN_WIDTH || rows < MIN_ROWS)
        .then(|| format!("Terminal too small: {width}x{rows}, needs {MIN_WIDTH}x{MIN_ROWS}"))
}

// [SOT:layout:density] comfortable from 100x30, compact above the floor and below that
/// How much the layout gives up on a terminal that is usable but not roomy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub enum Density {
    Comfortable,
    Compact,
}

#[cfg(test)]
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
#[cfg(test)]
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

/// Wraps a line to `width` columns at spaces; a word wider than a row is split. Continuation
/// rows keep the line's indent (and a list bullet's width).
pub fn wrap(spans: &[Span], width: usize) -> Vec<Vec<Span>> {
    wrap_at(spans, width).0
}

/// [`wrap`] and, for each row, the byte offset in the line's text where the row's own text
/// begins (not the indent a continuation row adds, not the blanks a break swallows).
pub fn wrap_at(spans: &[Span], width: usize) -> (Vec<Vec<Span>>, Vec<usize>) {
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

pub(super) fn to_rline(spans: &[Span]) -> RLine<'static> {
    RLine::from(
        spans
            .iter()
            .map(|s| RSpan::styled(s.text.clone(), palette::style(s.style)))
            .collect::<Vec<_>>(),
    )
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

/// The clipped diff above the prompt, at most `MAX_DIFF` rows; none while a question is open or text is typed.
fn diff_rows(app: &App) -> Option<Vec<RLine<'static>>> {
    let diff = app.diff.as_ref().filter(|_| app.approvals.is_empty() && app.input.is_empty())?;
    Some(diff.lines().iter().take(usize::from(MAX_DIFF)).map(|row| to_rline(&diff_spans(row))).collect())
}

/// The one notice line: the quit prompt, the last attach error, else the answer to a save whose menu has closed.
pub(super) fn notice(app: &App, now: Instant) -> Option<String> {
    app.notice(now)
        .or_else(|| app.attach_notice(now))
        .or_else(|| app.closed_menu_note())
        .map(str::to_owned)
}

/// Rows the chrome needs at least: the input box with one text row, and one row under it.
pub const MIN_CHROME: u16 = FRAME + 1 + 1;

/// The rows the full screen puts around its prompt, built once per draw: the diff band, the status
/// row, the strip, the agent rows, and the live rows of the stream.
pub struct Plan {
    pub(super) popup: Option<Vec<RLine<'static>>>,
    pub(super) strip: Option<RLine<'static>>,
    /// The status row shows: the indicator, or the rows below a scrolled-up window.
    status: bool,
    /// Rows held for the prompt or panel, the foot row and the blank row.
    reserved: u16,
    pub(super) agents: Vec<Vec<Span>>,
    /// The live rows of the stream: none while a popup is open.
    pub(super) live: Vec<RLine<'static>>,
}

impl Plan {
    /// The chrome of the full screen for a body of `rows` rows: the diff band, the status row, the strip
    /// and the agent rows; `reserved` rows are held for the prompt or panel, the foot row and the blank
    /// row, and a scrolled-up window keeps its status row. No menu, stats or question here.
    pub fn new_full(app: &App, width: u16, rows: u16, reserved: u16, scrolled: bool, now: Instant) -> Self {
        let w = usize::from(width);
        // a question takes the status row's place
        let asking = !app.approvals.is_empty();
        let mut plan = Plan {
            popup: diff_rows(app),
            status: !asking && (scrolled || indicator(app, w, now).is_some()),
            strip: strip_row(app, width),
            reserved,
            agents: agent_rows(app, w, now),
            live: Vec::new(),
        };
        let room = usize::from(rows.saturating_sub(plan.chrome_height()));
        match &mut plan.popup {
            Some(diff) => diff.truncate(room),
            None => plan.live = blocks::live_rows(app, width, now, usize::from(MAX_LIVE)),
        }
        plan
    }

    /// Every row the chrome takes but the diff band.
    pub fn chrome_height(&self) -> u16 {
        self.status_len() + self.strip_len() + self.reserved + self.agents_len()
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

    /// Rows of the diff band.
    pub fn band_len(&self) -> u16 {
        u16::try_from(self.popup.as_ref().map_or(0, Vec::len)).unwrap_or(u16::MAX)
    }
}
