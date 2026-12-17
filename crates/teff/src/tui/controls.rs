//! Toggles and sliders of a menu row: how a control is drawn and what a key does to it.

#![allow(dead_code, reason = "the select overlay draws and keys the controls")]

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::text::Span as RSpan;
use teff_core::protocol::{Control, ControlKind};

use super::palette;
use super::view::width_of;
use crate::transcript::Style;

/// What a key did to a control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlKey {
    /// The control does not take the key.
    Pass,
    /// The slider moved to this stop; nothing is saved.
    Move(usize),
    /// Save this value.
    Save(String),
    /// Open the editor for a typed value.
    Type,
    /// Put an unsaved move back.
    Back,
}

/// The control drawn in `width` columns; `at` is the stop shown, `focused` marks the selected row.
pub fn spans(control: &Control, at: Option<usize>, focused: bool, width: u16) -> Vec<RSpan<'static>> {
    if control.kind == ControlKind::Toggle {
        let on = control.stops.iter().position(|s| s.value == "true");
        let off = control.stops.iter().position(|s| s.value == "false");
        if let (Some(on), Some(off)) = (on, off) {
            let (glyph, stop, style) = if at == Some(on) {
                ("\u{2501}\u{2501}\u{25cf}", on, palette::style(Style::Ok))
            } else {
                ("\u{25cf}\u{2501}\u{2501}", off, palette::style(Style::Dim))
            };
            let label = control.stops.get(stop).map_or("", |s| s.label.as_str());
            return vec![RSpan::styled(format!("{glyph} {label}"), style)];
        }
        let mut spans = Vec::new();
        for (i, stop) in control.stops.iter().enumerate() {
            if i > 0 {
                spans.push(RSpan::raw("  "));
            }
            let style = if at == Some(i) {
                if focused {
                    palette::style(Style::Bold).patch(palette::selected())
                } else {
                    palette::style(Style::Bold)
                }
            } else {
                palette::style(Style::Dim)
            };
            spans.push(RSpan::styled(stop.label.clone(), style));
        }
        return spans;
    }
    let label = at.and_then(|i| control.stops.get(i)).map_or_else(|| "custom".to_owned(), |s| s.label.clone());
    let mut spans: Vec<RSpan<'static>> = Vec::new();
    if focused {
        spans.push(RSpan::styled("\u{2039} ".to_owned(), palette::style(Style::Dim)));
    }
    for (i, _) in control.stops.iter().enumerate() {
        if i > 0 {
            spans.push(RSpan::raw("\u{2501}\u{2501}"));
        }
        let (glyph, style) = if at == Some(i) {
            ('\u{25cf}', palette::style(Style::Path))
        } else if control.recommended == Some(i) {
            ('\u{25c6}', palette::style(Style::Dim))
        } else {
            ('\u{25cb}', palette::style(Style::Dim))
        };
        spans.push(RSpan::styled(glyph.to_string(), style));
    }
    if focused {
        spans.push(RSpan::styled(" \u{203a}".to_owned(), palette::style(Style::Dim)));
    }
    spans.push(RSpan::raw(format!("  {label}")));
    if spans.iter().map(|s| width_of(&s.content)).sum::<usize>() <= usize::from(width) {
        return spans;
    }
    vec![
        RSpan::styled("\u{2039} ".to_owned(), palette::style(Style::Dim)),
        RSpan::raw(label),
        RSpan::styled(" \u{203a}".to_owned(), palette::style(Style::Dim)),
    ]
}

/// The note under a slider: the recommended stop when `at` is not on it, else empty.
pub fn note(control: &Control, at: Option<usize>) -> String {
    match control.recommended {
        Some(i) if at != Some(i) => {
            control.stops.get(i).map_or_else(String::new, |s| format!("recommended: {}", s.label))
        }
        _ => String::new(),
    }
}

// [SOT:tui:controls] a toggle saves at once; a slider moves, is saved by Enter and put back by Esc
/// What `key` does to `control` standing at `at`.
pub fn on_key(control: &Control, at: Option<usize>, key: KeyEvent) -> ControlKey {
    if control.kind == ControlKind::Toggle {
        if !matches!(key.code, KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right) {
            return ControlKey::Pass;
        }
        let other = usize::from(at == Some(0));
        return match control.stops.get(other) {
            Some(stop) => ControlKey::Save(stop.value.clone()),
            None => ControlKey::Pass,
        };
    }
    let moved = match (at, control.current) {
        (Some(a), Some(c)) => a != c,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let last = control.stops.len().saturating_sub(1);
    match key.code {
        KeyCode::Right => ControlKey::Move(at.map_or(0, |i| (i + 1).min(last))),
        KeyCode::Left => ControlKey::Move(at.map_or(last, |i| i.saturating_sub(1))),
        KeyCode::Enter if moved => match at.and_then(|i| control.stops.get(i)) {
            Some(stop) => ControlKey::Save(stop.value.clone()),
            None => ControlKey::Pass,
        },
        KeyCode::Enter if control.typed => ControlKey::Type,
        KeyCode::Esc if moved => ControlKey::Back,
        _ => ControlKey::Pass,
    }
}
