//! The `/stats` screen in the live area (ADR 0007 section 6, mockup section 5): values only, one
//! per line, under section titles. Pure: a `StatsView` and a width in, rows out.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{BarPart, Op, StatsSpan, StatsTone, StatsView, StatsViewLine};
use unicode_width::UnicodeWidthChar;

use super::controls::{self, ControlKey};
use super::marks::{self, Mark};
use super::parts::{self, Ctx};
use super::theme::{self, Depth};
use super::{menu_search, overlay, palette};
use crate::transcript::Style;

/// Width of the label column.
const LABEL_COLS: usize = 18;

fn width(text: &str) -> usize {
    RSpan::raw(text).width()
}

fn tone(t: StatsTone) -> RStyle {
    palette::style(match t {
        StatsTone::Plain => Style::Plain,
        StatsTone::Dim => Style::Dim,
        StatsTone::Ok => Style::Ok,
        StatsTone::Warn => Style::Warn,
        StatsTone::Path => Style::Path,
        StatsTone::Err => Style::Err,
        StatsTone::Agent => Style::Agent,
        StatsTone::Shell => Style::Shell,
        StatsTone::Number => Style::Plain,
        StatsTone::Line => Style::Faint,
    })
}

/// A line that Up, Down and Enter can land on; the overlay with a bar leaves out the `context.*` lines.
fn selectable(v: &StatsView, l: &StatsViewLine, in_overlay: bool) -> bool {
    !l.section && !l.label.is_empty() && !(in_overlay && !v.bar.is_empty() && l.key.starts_with("context."))
}

/// The index in `v.lines` of the selected line: the named one, else the first selectable.
fn selected_index(v: &StatsView, in_overlay: bool) -> Option<usize> {
    v.selected
        .as_ref()
        .and_then(|key| v.lines.iter().position(|l| selectable(v, l, in_overlay) && &l.key == key))
        .or_else(|| v.lines.iter().position(|l| selectable(v, l, in_overlay)))
}

/// `text` cut into pieces of at most `cols` columns, keeping each piece's tone.
fn wrap(spans: &[StatsSpan], cols: usize) -> Vec<Vec<StatsSpan>> {
    let cols = cols.max(1);
    let mut rows: Vec<Vec<StatsSpan>> = vec![Vec::new()];
    let mut used = 0;
    for span in spans {
        let mut piece = String::new();
        for c in span.text.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > cols && used > 0 {
                if !piece.is_empty() {
                    rows.last_mut().expect("a row").push(StatsSpan { text: std::mem::take(&mut piece), tone: span.tone });
                }
                rows.push(Vec::new());
                used = 0;
                if c == ' ' {
                    continue;
                }
            }
            piece.push(c);
            used += w;
        }
        if !piece.is_empty() {
            rows.last_mut().expect("a row").push(StatsSpan { text: piece, tone: span.tone });
        }
    }
    rows
}

fn row(spans: Vec<RSpan<'static>>, picked: bool) -> RLine<'static> {
    if !picked {
        return RLine::from(spans);
    }
    let reverse = palette::style(Style::Reverse);
    RLine::from(spans.into_iter().map(|s| RSpan::styled(s.content.clone(), s.style.patch(reverse))).collect::<Vec<_>>())
}

fn value_spans(value: &[StatsSpan]) -> Vec<RSpan<'static>> {
    value.iter().map(|s| RSpan::styled(s.text.clone(), tone(s.tone))).collect()
}

/// The columns kept at the right of the bar for the percent (or the tokens) and a blank column.
const BAR_ROOM: usize = 11;
/// The width of the tokens column of the legend.
const TOKEN_COLS: usize = 6;

/// Tokens in words: `812`, `4.0k`, `84k`, `1.2M`.
fn tokens_word(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 10_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else if n < 1_000_000 {
        format!("{}k", (n + 500) / 1_000)
    } else {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    }
}

/// A share of the window in percent from permille, at least 1 for a part that holds tokens.
fn percent_word(part: &BarPart) -> String {
    let pct = (u32::from(part.permille) + 5) / 10;
    format!("{}%", if part.tokens > 0 { pct.max(1) } else { pct })
}

// [SOT:tui:context-bar-draw] the context bar, the note under it and the legend with its columns
fn bar_row(v: &StatsView, cols: usize, ctx: Ctx) -> Vec<RSpan<'static>> {
    let known = v.bar.iter().any(|p| matches!(p.tone, StatsTone::Line));
    let used: u64 = v.bar.iter().filter(|p| !matches!(p.tone, StatsTone::Line)).map(|p| p.tokens).sum();
    let free: u64 = v.bar.iter().filter(|p| matches!(p.tone, StatsTone::Line)).map(|p| p.tokens).sum();
    let right = if known {
        let total = used + free;
        let pct = (used * 100 + total / 2).checked_div(total).unwrap_or(0);
        format!("{pct}% used")
    } else {
        format!("{} tokens", tokens_word(used))
    };
    let room = BAR_ROOM.max(width(&right) + 1);
    let bar = parts::bar_at(&v.bar, cols.saturating_sub(room), ctx);
    parts::spread(bar, vec![RSpan::styled(right, palette::style(Style::Plain))], cols)
}

fn legend_rows(v: &StatsView, cols: usize, ctx: Ctx) -> Vec<Vec<RSpan<'static>>> {
    let known = v.bar.iter().any(|p| matches!(p.tone, StatsTone::Line));
    let letters = parts::letters(&v.bar);
    v.bar
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let token = parts::tone_token(p.tone);
            let square = if ctx.depth == Depth::None {
                RSpan::raw(letters.get(i).copied().unwrap_or('#').to_string())
            } else {
                let (glyph, token) = marks::mark(Mark::Legend(token), ctx.plain);
                RSpan::styled(glyph, parts::style_at(token, ctx.depth))
            };
            // the part that is still free is dim, as the numbers of it
            let text = palette::style(if matches!(p.tone, StatsTone::Line) { Style::Dim } else { Style::Plain });
            let left = vec![square, RSpan::raw(" "), RSpan::styled(p.label.clone(), text)];
            let mut right = format!("{:>TOKEN_COLS$}", tokens_word(p.tokens));
            if known {
                right.push_str(&format!("  {:>4}", percent_word(p)));
            }
            parts::spread(left, vec![RSpan::styled(right, text)], cols)
        })
        .collect()
}

/// The title of a section next to the bar: the context section is the window, the others start with a capital.
fn bar_title(l: &StatsViewLine) -> String {
    if l.key == "context" {
        return "Context window".to_owned();
    }
    capital(&l.label)
}

/// `text` with a capital first letter.
fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// The body drawn at one colour depth, for the context bar without colour.
pub fn body_at(v: &StatsView, cols: u16, in_overlay: bool, depth: Depth) -> (Vec<RLine<'static>>, Option<usize>) {
    let width16 = cols;
    let cols = usize::from(cols).max(1);
    let dim = palette::style(Style::Dim);
    let ctx = Ctx { depth, plain: marks::plain() };
    let mark = |spans: Vec<RSpan<'static>>, picked: bool| -> RLine<'static> {
        if in_overlay { overlay::row(spans, Vec::new(), width16.saturating_add(2), picked) } else { row(spans, picked) }
    };
    let plain = |spans: Vec<RSpan<'static>>| -> RLine<'static> {
        if in_overlay {
            let mut lead = vec![RSpan::raw("  ")];
            lead.extend(spans);
            RLine::from(lead)
        } else {
            RLine::from(spans)
        }
    };
    let barred = in_overlay && !v.bar.is_empty();
    let (mut bar_done, mut legend_done) = (!barred, !barred);
    let mut out = Vec::new();
    let picked = selected_index(v, in_overlay);
    let mut selected_row = None;
    for (i, l) in v.lines.iter().enumerate() {
        if l.section {
            if bar_done && !legend_done {
                out.extend(legend_rows(v, cols, ctx).into_iter().map(&plain));
                legend_done = true;
            }
            if i > 0 {
                out.push(RLine::default());
            }
            if barred {
                out.push(plain(vec![RSpan::styled(bar_title(l), dim)]));
            } else {
                let title = palette::style(Style::Primary).add_modifier(Modifier::BOLD);
                out.push(plain(vec![RSpan::styled(l.label.clone(), title)]));
            }
            if !bar_done {
                out.push(plain(bar_row(v, cols, ctx)));
                bar_done = true;
            }
            continue;
        }
        if !bar_done {
            out.push(plain(bar_row(v, cols, ctx)));
            bar_done = true;
        }
        // the bar and its legend show the parts: only the sentence under the bar is a row, dim
        if barred && l.key.starts_with("context.") {
            if l.key == "context.total" {
                let text: String = l.value.iter().map(|s| s.text.as_str()).collect();
                let spans = [StatsSpan { text, tone: StatsTone::Dim }];
                out.extend(wrap(&spans, cols).into_iter().map(|piece| plain(value_spans(&piece))));
            }
            continue;
        }
        let is_picked = picked == Some(i);
        if is_picked {
            selected_row = Some(out.len());
        }
        let is_picked = is_picked && !barred;
        if l.label.is_empty() {
            for piece in wrap(&l.value, cols) {
                out.push(plain(value_spans(&piece)));
            }
            continue;
        }
        let label_cols = if width(&l.label) < LABEL_COLS { LABEL_COLS } else { width(&l.label) + 2 };
        let value: usize = l.value.iter().map(|s| width(&s.text)).sum();
        // next to the bar a label starts with a capital and is plain
        let (name, name_style) = if barred { (capital(&l.label), palette::style(Style::Plain)) } else { (l.label.clone(), dim) };
        let label = |pad: usize| RSpan::styled(format!("{name}{}", " ".repeat(pad)), name_style);
        if label_cols + value <= cols {
            if in_overlay {
                // the value stands flush right, in one column with the bar and the legend
                out.push(overlay::row(vec![label(0)], value_spans(&l.value), width16.saturating_add(2), is_picked));
            } else {
                let mut spans = vec![label(label_cols - width(&l.label))];
                spans.extend(value_spans(&l.value));
                out.push(mark(spans, is_picked));
            }
        } else {
            out.push(mark(vec![label(0)], is_picked));
            for piece in wrap(&l.value, cols.saturating_sub(2)) {
                let mut spans = vec![RSpan::raw("  ")];
                spans.extend(value_spans(&piece));
                out.push(mark(spans, is_picked));
            }
        }
    }
    if !legend_done {
        if !bar_done {
            out.push(plain(bar_row(v, cols, ctx)));
        }
        out.extend(legend_rows(v, cols, ctx).into_iter().map(&plain));
    }
    (out, selected_row)
}

/// The numbers under their section titles and the selected row; an overlay indents every row by the bar column.
pub fn body(v: &StatsView, cols: u16, in_overlay: bool) -> (Vec<RLine<'static>>, Option<usize>) {
    body_at(v, cols, in_overlay, theme::depth())
}

/// The screen as rows, with how many rows the header takes and which row is selected.
fn render(v: &StatsView, cols: u16) -> (Vec<RLine<'static>>, usize, Option<usize>) {
    let cols = usize::from(cols).max(1);
    let bold = palette::style(Style::Bold);
    let dim = palette::style(Style::Dim);
    let mut head = vec![RSpan::styled("stats", bold), RSpan::styled(format!(" {}", v.title), dim)];
    let mut hints: Vec<RSpan<'static>> = Vec::new();
    for (i, k) in v.keys.iter().enumerate() {
        if i > 0 {
            hints.push(RSpan::raw("  "));
        }
        hints.push(RSpan::styled(k.key.clone(), palette::style(Style::Primary)));
        hints.push(RSpan::raw(format!(" {}", k.label)));
    }
    let left: usize = head.iter().map(RSpan::width).sum();
    let right: usize = hints.iter().map(RSpan::width).sum();
    let mut out = Vec::new();
    if hints.is_empty() {
        out.push(RLine::from(head));
    } else if left + 2 + right <= cols {
        head.push(RSpan::raw(" ".repeat(cols - left - right)));
        head.extend(hints);
        out.push(RLine::from(head));
    } else {
        out.push(RLine::from(head));
        out.push(RLine::from(hints));
    }
    let header = out.len();

    let (rows, picked) = body(v, u16::try_from(cols).unwrap_or(u16::MAX), false);
    let selected_row = picked.map(|at| at + header);
    out.extend(rows);
    out.push(RLine::from(RSpan::styled(v.footer.clone(), dim)));
    (out, header, selected_row)
}

/// Every row of the screen at `cols` columns; the live area draws [`window`] of it.
#[cfg_attr(not(test), allow(dead_code))]
pub fn lines(v: &StatsView, cols: u16) -> Vec<RLine<'static>> {
    render(v, cols).0
}

/// At most `cap` rows: the header and footer stay, the numbers scroll to keep the selected
/// line in view.
pub fn window(v: &StatsView, cols: u16, cap: usize) -> Vec<RLine<'static>> {
    let (all, header, selected) = render(v, cols);
    let body_end = all.len() - 1;
    let room = cap.saturating_sub(header + 1).max(1);
    if body_end - header <= room {
        return all;
    }
    let at = selected.unwrap_or(header).clamp(header, body_end - 1);
    let top = if at < header + room { header } else { at + 1 - room };
    let mut out: Vec<RLine<'static>> = all[..header].to_vec();
    out.extend_from_slice(&all[top..top + room]);
    out.push(all[body_end].clone());
    out
}

fn act_with(v: &StatsView, key: &str, input: Option<String>, in_overlay: bool) -> Op {
    let row = selected_index(v, in_overlay).map(|i| v.lines[i].key.clone());
    Op::MenuAction { menu: v.menu.clone(), row, key: key.to_owned(), input }
}

fn act(v: &StatsView, key: &str, in_overlay: bool) -> Op {
    act_with(v, key, None, in_overlay)
}

/// A key on the screen; only the overlay has a bar, so a view without one is the inline screen.
pub fn on_key(v: &mut StatsView, key: KeyEvent) -> Option<Op> {
    let in_overlay = !v.bar.is_empty();
    on_key_in(v, key, in_overlay)
}

/// A key on the screen, drawn as an overlay or inline: the selection, the period, the tab, `esc`, Enter and the listed keys (also as chords).
pub fn on_key_in(v: &mut StatsView, key: KeyEvent, in_overlay: bool) -> Option<Op> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if let Some(name) = menu_search::chord(key, |n| v.keys.iter().any(|k| k.key == n)) {
        return Some(act(v, &name, in_overlay));
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let step = |v: &mut StatsView, down: bool| {
        let Some(at) = selected_index(v, in_overlay) else { return };
        let next = if down {
            (at + 1..v.lines.len()).find(|&i| selectable(v, &v.lines[i], in_overlay))
        } else {
            (0..at).rev().find(|&i| selectable(v, &v.lines[i], in_overlay))
        };
        if let Some(i) = next {
            v.selected = Some(v.lines[i].key.clone());
        }
    };
    match key.code {
        KeyCode::Up => {
            step(v, false);
            None
        }
        KeyCode::Down => {
            step(v, true);
            None
        }
        KeyCode::Left | KeyCode::Right => {
            let control = v.period.clone()?;
            let value = match controls::on_key(&control, control.current, key) {
                ControlKey::Move(at) => control.stops.get(at).map(|s| s.value.clone()),
                ControlKey::Save(value) => Some(value),
                _ => None,
            }?;
            Some(act_with(v, &control.key, Some(value), in_overlay))
        }
        KeyCode::Tab | KeyCode::BackTab => menu_search::tab_command(&v.tabs, v.tab, key.code == KeyCode::BackTab),
        KeyCode::Esc => Some(act(v, "esc", in_overlay)),
        KeyCode::Enter => selected_index(v, in_overlay).map(|_| act(v, "enter", in_overlay)),
        KeyCode::Char(c) => {
            let name = c.to_string();
            v.keys.iter().any(|k| k.key == name).then(|| act(v, &name, in_overlay))
        }
        _ => None,
    }
}
