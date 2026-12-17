//! The first screen: the wordmark centred above the prompt, until the first turn.

#![allow(dead_code, reason = "the full screen draws the first screen")]

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style as RStyle;
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::Paragraph;
use teff_core::protocol::OrchestratorState;

use super::app::App;
use super::blocks::Store;
use super::theme::{self, Depth, Token};
use super::{complete, palette};
use crate::transcript::Style;

/// The wordmark, 19 columns by 6 rows; `#` is a lit module.
pub const GLYPHS: [&str; 6] = [
    ".#.........###..###",
    "####.####..#....#..",
    ".#...#..#.####.####",
    ".#...####..#....#..",
    ".#...#.....#....#..",
    ".###.####..#....#..",
];

const FACE: [Token; 6] = [
    Token::Logo1,
    Token::Logo2,
    Token::Logo3,
    Token::Logo4,
    Token::Logo5,
    Token::Logo6,
];

/// Where the parts of the first screen stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HomeLayout {
    pub logo: Rect,
    pub note: Rect,
    pub prompt: Rect,
    pub foot: Rect,
}

fn lit(row: usize, col: usize) -> bool {
    GLYPHS.get(row).and_then(|r| r.as_bytes().get(col)) == Some(&b'#')
}

// [SOT:tui:logo] the colour of one module of the wordmark grid
/// The colour of one module of the wordmark grid (7 rows by 20 columns).
pub fn cell(row: usize, col: usize) -> Option<Token> {
    if row >= 7 || col >= 20 {
        return None;
    }
    if lit(row, col) {
        return FACE.get(row).copied();
    }
    let up = row > 0 && lit(row - 1, col);
    let up_left = row > 0 && col > 0 && lit(row - 1, col - 1);
    (up || up_left).then_some(Token::LogoShade)
}

/// The wordmark that fits `width` by `height`: large, small, or no rows.
pub fn logo(width: u16, height: u16) -> Vec<RLine<'static>> {
    logo_at(width, height, theme::depth())
}

/// [`logo`] for a colour depth.
pub fn logo_at(width: u16, height: u16, depth: Depth) -> Vec<RLine<'static>> {
    if width >= 44 && height >= 20 {
        logo_rows(true, depth)
    } else if width >= 24 && height >= 14 {
        logo_rows(false, depth)
    } else {
        Vec::new()
    }
}

fn logo_rows(big: bool, depth: Depth) -> Vec<RLine<'static>> {
    let coloured = palette::surface_at(Token::Ground, depth).is_some();
    let mut rows = Vec::new();
    if big {
        for r in 0..7 {
            let mut spans: Vec<RSpan<'static>> = Vec::new();
            if coloured {
                for c in 0..20 {
                    match cell(r, c).and_then(|t| theme::color_at(t, depth, false)) {
                        Some(bg) => spans.push(RSpan::styled("  ", RStyle::default().bg(bg))),
                        None => spans.push(RSpan::raw("  ")),
                    }
                }
            } else {
                let text: String = (0..20)
                    .map(|c| if lit(r, c) { "\u{2588}\u{2588}" } else { "  " })
                    .collect();
                spans.push(RSpan::raw(text));
            }
            rows.push(RLine::from(spans));
        }
        return rows;
    }
    for k in 0..4 {
        let mut spans: Vec<RSpan<'static>> = Vec::new();
        for c in 0..20 {
            if coloured {
                let up = cell(2 * k, c);
                let low = if 2 * k + 1 < 7 { cell(2 * k + 1, c) } else { None };
                match (up, low) {
                    (Some(up), Some(low)) => {
                        let mut style = RStyle::default();
                        if let Some(fg) = theme::color_at(up, depth, true) {
                            style = style.fg(fg);
                        }
                        if let Some(bg) = theme::color_at(low, depth, false) {
                            style = style.bg(bg);
                        }
                        spans.push(RSpan::styled("\u{2580}", style));
                    }
                    (Some(up), None) => {
                        let mut style = RStyle::default();
                        if let Some(fg) = theme::color_at(up, depth, true) {
                            style = style.fg(fg);
                        }
                        spans.push(RSpan::styled("\u{2580}", style));
                    }
                    (None, Some(low)) => {
                        let mut style = RStyle::default();
                        if let Some(fg) = theme::color_at(low, depth, true) {
                            style = style.fg(fg);
                        }
                        spans.push(RSpan::styled("\u{2584}", style));
                    }
                    (None, None) => spans.push(RSpan::raw(" ")),
                }
            } else {
                let up = lit(2 * k, c);
                let low = lit(2 * k + 1, c);
                let ch = match (up, low) {
                    (true, true) => '\u{2588}',
                    (true, false) => '\u{2580}',
                    (false, true) => '\u{2584}',
                    (false, false) => ' ',
                };
                spans.push(RSpan::raw(ch.to_string()));
            }
        }
        rows.push(RLine::from(spans));
    }
    rows
}

/// Whether the first screen shows: no turn yet and nothing in the store but the welcome.
pub fn shows(app: &App, store: &Store) -> bool {
    app.turns == 0
        && !app.turn_running
        && app.approvals.is_empty()
        && app.focus.is_none()
        && store.only_welcome()
}

/// The rects of the first screen in `area` for a prompt of `prompt_h` rows; `None` when they do not fit.
pub fn layout(area: Rect, prompt_h: u16) -> Option<HomeLayout> {
    let base = prompt_h.saturating_add(2);
    if base > area.height {
        return None;
    }
    let big = area.width >= 44 && area.height >= 20 && base.saturating_add(9) <= area.height;
    let small = area.width >= 24 && area.height >= 14 && base.saturating_add(5) <= area.height;
    let (logo_h, gap) = if big {
        (7, 2)
    } else if small {
        (4, 1)
    } else {
        (0, 0)
    };
    let total = logo_h + gap + base;
    let free = area.height - total;
    let above = free / 2;
    let top = area.y + above;
    let pw = 76.min(area.width.saturating_sub(4));
    let px = area.x + (area.width - pw) / 2;
    let prompt_y = top + logo_h + gap;
    let foot_y = prompt_y + prompt_h;
    let note_y = foot_y + 1;
    Some(HomeLayout {
        logo: Rect::new(px, top, pw, logo_h),
        note: Rect::new(px, note_y, pw, 1),
        prompt: Rect::new(px, prompt_y, pw, prompt_h),
        foot: Rect::new(px, foot_y, pw, 1),
    })
}

// [SOT:tui:home] draws the wordmark and the note; the prompt and the foot are the caller's
/// Draws the wordmark and the note; the caller draws the prompt and the foot.
pub fn draw(frame: &mut Frame, app: &App, layout: &HomeLayout) {
    let overlay = app.menu.is_some() || app.stats.is_some();
    let list = app.menu.is_none()
        && app.stats.is_none()
        && app.approvals.is_empty()
        && complete::choices(&app.commands, &app.input.text()) > 0;
    if !overlay && !list && layout.logo.height > 0 {
        let depth = theme::depth();
        let rows = if layout.logo.height >= 7 {
            logo_rows(true, depth)
        } else if layout.logo.height >= 4 {
            logo_rows(false, depth)
        } else {
            Vec::new()
        };
        let w: u16 = if layout.logo.height >= 7 { 40 } else { 20 };
        let h = u16::try_from(rows.len()).unwrap_or(u16::MAX);
        if w <= layout.logo.width && h <= layout.logo.height {
            let x = layout.logo.x + (layout.logo.width - w) / 2;
            let y = layout.logo.y + (layout.logo.height - h) / 2;
            frame.render_widget(Paragraph::new(Text::from(rows)), Rect::new(x, y, w, h));
        }
    }
    let running = app
        .orchestrators
        .iter()
        .filter(|o| !matches!(o.state, OrchestratorState::Stopped | OrchestratorState::Expired))
        .count();
    if running > 1 && layout.note.height > 0 && layout.note.width > 0 {
        let line = RLine::from(RSpan::styled(
            format!("{running} sessions"),
            palette::style(Style::Dim),
        ));
        frame.render_widget(Paragraph::new(line), layout.note);
    }
}
