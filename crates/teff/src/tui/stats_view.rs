//! The `/stats` screen in the live area (ADR 0007 section 6, mockup section 5): values only, one
//! per line, under section titles. Pure: a `StatsView` and a width in, rows out.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{Op, StatsSpan, StatsTone, StatsView, StatsViewLine};
use unicode_width::UnicodeWidthChar;

use super::palette;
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
    })
}

/// A line that Up, Down and Enter can land on: a label with a value, not a title.
fn selectable(l: &StatsViewLine) -> bool {
    !l.section && !l.label.is_empty()
}

/// The index in `v.lines` of the selected line: the named one, else the first selectable.
fn selected_index(v: &StatsView) -> Option<usize> {
    v.selected
        .as_ref()
        .and_then(|key| v.lines.iter().position(|l| selectable(l) && &l.key == key))
        .or_else(|| v.lines.iter().position(selectable))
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

    let picked = selected_index(v);
    let mut selected_row = None;
    for (i, l) in v.lines.iter().enumerate() {
        if l.section {
            if i > 0 {
                out.push(RLine::default());
            }
            let title = palette::style(Style::Primary).add_modifier(Modifier::BOLD);
            out.push(RLine::from(RSpan::styled(l.label.clone(), title)));
            continue;
        }
        let is_picked = picked == Some(i);
        if is_picked {
            selected_row = Some(out.len());
        }
        if l.label.is_empty() {
            for piece in wrap(&l.value, cols) {
                out.push(row(value_spans(&piece), false));
            }
            continue;
        }
        let label_cols = if width(&l.label) < LABEL_COLS { LABEL_COLS } else { width(&l.label) + 2 };
        let value: usize = l.value.iter().map(|s| width(&s.text)).sum();
        let label = |pad: usize| RSpan::styled(format!("{}{}", l.label, " ".repeat(pad)), dim);
        if label_cols + value <= cols {
            let mut spans = vec![label(label_cols - width(&l.label))];
            spans.extend(value_spans(&l.value));
            out.push(row(spans, is_picked));
        } else {
            out.push(row(vec![label(0)], is_picked));
            for piece in wrap(&l.value, cols.saturating_sub(2)) {
                let mut spans = vec![RSpan::raw("  ")];
                spans.extend(value_spans(&piece));
                out.push(row(spans, is_picked));
            }
        }
    }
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

fn act(v: &StatsView, key: &str) -> Op {
    let row = selected_index(v).map(|i| v.lines[i].key.clone());
    Op::MenuAction { menu: v.menu.clone(), row, key: key.to_owned(), input: None }
}

/// A key on the screen: Up and Down move the selection past the titles; `esc`, Enter and the
/// listed keys go to the engine, which answers with a new screen or `MenuClosed`.
pub fn on_key(v: &mut StatsView, key: KeyEvent) -> Option<Op> {
    if key.kind == KeyEventKind::Release || key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    let step = |v: &mut StatsView, down: bool| {
        let Some(at) = selected_index(v) else { return };
        let next = if down {
            (at + 1..v.lines.len()).find(|&i| selectable(&v.lines[i]))
        } else {
            (0..at).rev().find(|&i| selectable(&v.lines[i]))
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
        KeyCode::Esc => Some(act(v, "esc")),
        KeyCode::Enter => selected_index(v).map(|_| act(v, "enter")),
        KeyCode::Char(c) => {
            let name = c.to_string();
            v.keys.iter().any(|k| k.key == name).then(|| act(v, &name))
        }
        _ => None,
    }
}
