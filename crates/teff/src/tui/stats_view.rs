//! The `/stats` screen in the live area (ADR 0007 section 6, mockup section 5): values only, one
//! per line, under section titles. Pure: a `StatsView` and a width in, rows out.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style as RStyle};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{Op, StatsSpan, StatsTone, StatsView, StatsViewLine};
use unicode_width::UnicodeWidthChar;

use super::controls::{self, ControlKey};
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

/// The body drawn at one colour depth, for the context bar without colour.
#[cfg_attr(not(test), allow(dead_code))]
pub fn body_at(v: &StatsView, cols: u16, in_overlay: bool, _depth: super::theme::Depth) -> (Vec<RLine<'static>>, Option<usize>) {
    body(v, cols, in_overlay)
}

/// The numbers under their section titles and the selected row; an overlay indents every row by the bar column.
pub fn body(v: &StatsView, cols: u16, in_overlay: bool) -> (Vec<RLine<'static>>, Option<usize>) {
    let width16 = cols;
    let cols = usize::from(cols).max(1);
    let dim = palette::style(Style::Dim);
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
    let mut out = Vec::new();
    let picked = selected_index(v);
    let mut selected_row = None;
    for (i, l) in v.lines.iter().enumerate() {
        if l.section {
            if i > 0 {
                out.push(RLine::default());
            }
            let title = palette::style(Style::Primary).add_modifier(Modifier::BOLD);
            out.push(plain(vec![RSpan::styled(l.label.clone(), title)]));
            continue;
        }
        let is_picked = picked == Some(i);
        if is_picked {
            selected_row = Some(out.len());
        }
        if l.label.is_empty() {
            for piece in wrap(&l.value, cols) {
                out.push(plain(value_spans(&piece)));
            }
            continue;
        }
        let label_cols = if width(&l.label) < LABEL_COLS { LABEL_COLS } else { width(&l.label) + 2 };
        let value: usize = l.value.iter().map(|s| width(&s.text)).sum();
        let label = |pad: usize| RSpan::styled(format!("{}{}", l.label, " ".repeat(pad)), dim);
        if label_cols + value <= cols {
            let mut spans = vec![label(label_cols - width(&l.label))];
            spans.extend(value_spans(&l.value));
            out.push(mark(spans, is_picked));
        } else {
            out.push(mark(vec![label(0)], is_picked));
            for piece in wrap(&l.value, cols.saturating_sub(2)) {
                let mut spans = vec![RSpan::raw("  ")];
                spans.extend(value_spans(&piece));
                out.push(mark(spans, is_picked));
            }
        }
    }
    (out, selected_row)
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

fn act_with(v: &StatsView, key: &str, input: Option<String>) -> Op {
    let row = selected_index(v).map(|i| v.lines[i].key.clone());
    Op::MenuAction { menu: v.menu.clone(), row, key: key.to_owned(), input }
}

fn act(v: &StatsView, key: &str) -> Op {
    act_with(v, key, None)
}

/// A key on the screen: the selection, the period, the tab, `esc`, Enter and the listed keys (also as chords).
pub fn on_key(v: &mut StatsView, key: KeyEvent) -> Option<Op> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    if let Some(name) = menu_search::chord(key, |n| v.keys.iter().any(|k| k.key == n)) {
        return Some(act(v, &name));
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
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
        KeyCode::Left | KeyCode::Right => {
            let control = v.period.clone()?;
            let value = match controls::on_key(&control, control.current, key) {
                ControlKey::Move(at) => control.stops.get(at).map(|s| s.value.clone()),
                ControlKey::Save(value) => Some(value),
                _ => None,
            }?;
            Some(act_with(v, &control.key, Some(value)))
        }
        KeyCode::Tab | KeyCode::BackTab => menu_search::tab_command(&v.tabs, v.tab, key.code == KeyCode::BackTab),
        KeyCode::Esc => Some(act(v, "esc")),
        KeyCode::Enter => selected_index(v).map(|_| act(v, "enter")),
        KeyCode::Char(c) => {
            let name = c.to_string();
            v.keys.iter().any(|k| k.key == name).then(|| act(v, &name))
        }
        _ => None,
    }
}
