//! The sidebar: the context meter, the cached share, the cost, the elapsed time, the plan and
//! the changed files, as rows at the width it is given.

#![allow(dead_code, reason = "the sidebar is drawn by the frame unit and read by the frozen test")]

use std::time::Instant;

use ratatui::text::{Line as RLine, Span as RSpan};

use super::app::App;
use super::block::{PlanNote, SidebarMode};
use super::palette;
use super::view;
use crate::transcript::{Span, Style};

/// The columns the sidebar takes when it is a column.
pub const SIDEBAR_COLS: u16 = 32;
/// Columns from which the sidebar is a column rather than an overlay.
const COLUMN_FROM: u16 = 120;
/// Rows the plan's steps may take.
const PLAN_ROWS: usize = 8;
/// Rows the changed files may take.
const FILE_ROWS: usize = 10;

/// Whether the sidebar is pinned open or shut; `None` follows the width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SidebarState {
    pub pinned: Option<bool>,
}

impl SidebarState {
    /// Where the sidebar shows at `width`.
    pub fn mode(&self, width: u16) -> SidebarMode {
        let wide = width >= COLUMN_FROM;
        match self.pinned {
            None if wide => SidebarMode::Column,
            None => SidebarMode::Hidden,
            Some(true) if wide => SidebarMode::Column,
            Some(true) => SidebarMode::Overlay,
            Some(false) => SidebarMode::Hidden,
        }
    }

    /// The palette key: open it when it was hidden, hide it otherwise.
    pub fn toggle(&mut self, width: u16) {
        self.pinned = Some(self.mode(width) == SidebarMode::Hidden);
    }
}

// [SOT:tui:sidebar] the sidebar's rows: a pure function of the app and the clock
/// Exactly `height` rows, each at most `width` columns, section by section from the top.
pub fn rows(app: &App, width: u16, height: u16, now: Instant) -> Vec<RLine<'static>> {
    let w = usize::from(width);
    let totals = app.totals();
    let mut out: Vec<RLine<'static>> = Vec::new();

    out.push(title("context"));
    out.push(meter(totals.context_percent()));
    out.push(blank());

    out.push(title("cache"));
    out.push(text(format!("{}% cached", totals.cache_percent())));
    out.push(blank());

    out.push(title("cost"));
    out.push(text(format!("${:.2}", totals.cost_usd)));
    out.push(blank());

    out.push(title("time"));
    out.push(text(view::elapsed(now.saturating_duration_since(app.since))));
    out.push(blank());

    out.push(title("plan"));
    match &app.plan {
        Some(plan) => plan_rows(plan, w, &mut out),
        None => out.push(none()),
    }
    out.push(blank());

    out.push(title("files"));
    if app.changed.is_empty() {
        out.push(none());
    } else {
        file_rows(&app.changed, w, &mut out);
    }

    for row in &mut out {
        clip(row, w);
    }
    out.truncate(usize::from(height));
    while out.len() < usize::from(height) {
        out.push(RLine::from(""));
    }
    out
}

/// The meter `[#####-----] 41%`, coloured by the context share.
fn meter(percent: u32) -> RLine<'static> {
    let filled = percent.div_ceil(10) as usize;
    let bar = format!("[{}{}] {percent}%", "#".repeat(filled), "-".repeat(10 - filled));
    let style = match percent {
        0..=69 => Style::Ok,
        70..=89 => Style::Warn,
        _ => Style::Err,
    };
    RLine::from(RSpan::styled(bar, palette::style(style)))
}

/// The understanding, then its steps `1. text`; eight rows of steps at most, then `+N more`.
fn plan_rows(plan: &PlanNote, width: usize, out: &mut Vec<RLine<'static>>) {
    for row in view::wrap(&[Span::plain(plan.understanding.clone())], width) {
        out.push(line(row));
    }
    let mut used = 0;
    let mut done = 0;
    for (i, step) in plan.steps.iter().enumerate() {
        let wrapped = view::wrap(&[Span::plain(format!("{}. {step}", i + 1))], width);
        if used + wrapped.len() > PLAN_ROWS {
            break;
        }
        used += wrapped.len();
        done = i + 1;
        for row in wrapped {
            out.push(line(row));
        }
    }
    let rest = plan.steps.len() - done;
    if rest > 0 {
        out.push(RLine::from(RSpan::styled(format!("+{rest} more"), palette::style(Style::Dim))));
    }
}

/// The changed paths, newest first; ten rows at most, then `+N more`.
fn file_rows(changed: &[String], width: usize, out: &mut Vec<RLine<'static>>) {
    let total = changed.len();
    for path in changed.iter().rev().take(FILE_ROWS) {
        out.push(text(cut_left(path, width)));
    }
    let rest = total - total.min(FILE_ROWS);
    if rest > 0 {
        out.push(RLine::from(RSpan::styled(format!("+{rest} more"), palette::style(Style::Dim))));
    }
}

/// `text` unchanged when it fits, else its end prefixed with an ellipsis.
fn cut_left(text: &str, width: usize) -> String {
    if RSpan::raw(text).width() <= width {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(width.saturating_sub(1));
    format!("\u{2026}{}", chars[start..].iter().collect::<String>())
}

/// A section title: a dim lowercase word.
fn title(word: &'static str) -> RLine<'static> {
    RLine::from(RSpan::styled(word, palette::style(Style::Dim)))
}

/// A section with nothing to show.
fn none() -> RLine<'static> {
    title("none")
}

/// A blank separating row.
fn blank() -> RLine<'static> {
    RLine::from("")
}

fn text(body: String) -> RLine<'static> {
    RLine::from(RSpan::styled(body, palette::style(Style::Plain)))
}

fn line(spans: Vec<Span>) -> RLine<'static> {
    RLine::from(
        spans
            .into_iter()
            .map(|s| RSpan::styled(s.text, palette::style(s.style)))
            .collect::<Vec<_>>(),
    )
}

/// Cuts `line` to `width` columns.
fn clip(line: &mut RLine<'static>, width: usize) {
    let mut left = width;
    let mut kept: Vec<RSpan<'static>> = Vec::new();
    for span in line.spans.drain(..) {
        let w = RSpan::raw(span.content.as_ref()).width();
        if w <= left {
            left -= w;
            kept.push(span);
        } else {
            kept.push(RSpan::styled(fit(span.content.as_ref(), left), span.style));
            break;
        }
    }
    line.spans = kept;
}

/// `text`'s first `width` columns.
fn fit(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = RSpan::raw(ch.to_string()).width();
        if used + w > width {
            break;
        }
        used += w;
        out.push(ch);
    }
    out
}