//! The dialog stack: overlays drawn over the transcript; the top one takes the keys (43-07a).

#![allow(dead_code, reason = "the full-frame screen pushes, draws and sends keys to the dialogs")]

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line as RLine, Span as RSpan, Text};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use super::block::Keyed;
use super::cmdpalette::{PaletteKey, PaletteState};

/// The deepest the stack goes; a push beyond it is ignored.
pub const MAX_DEPTH: usize = 4;

#[derive(Clone, Debug)]
pub enum Dialog {
    Notice { title: String, rows: Vec<String> },
    Palette(PaletteState),
}

// [SOT:tui:dialog] the open dialogs, the last pushed on top
#[derive(Clone, Debug, Default)]
pub struct DialogStack {
    stack: Vec<Dialog>,
}

impl DialogStack {
    pub fn push(&mut self, dialog: Dialog) {
        if self.stack.len() < MAX_DEPTH {
            self.stack.push(dialog);
        }
    }

    pub fn pop(&mut self) -> Option<Dialog> {
        self.stack.pop()
    }

    pub fn top(&self) -> Option<&Dialog> {
        self.stack.last()
    }

    pub fn top_mut(&mut self) -> Option<&mut Dialog> {
        self.stack.last_mut()
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }

    /// `Pass` on an empty stack; otherwise the top dialog takes the key and `Esc` pops it.
    pub fn on_key(&mut self, key: KeyEvent) -> Keyed {
        if self.stack.is_empty() {
            return Keyed::Pass;
        }
        // Esc unwinds one level of either kind, before the dialog sees it
        if key.code == KeyCode::Esc {
            self.stack.pop();
            return Keyed::Taken;
        }
        let Some(dialog) = self.stack.last_mut() else {
            return Keyed::Pass;
        };
        let mut close = true;
        let mut run = None;
        match dialog {
            Dialog::Notice { .. } => close = matches!(key.code, KeyCode::Enter | KeyCode::Char('q')),
            Dialog::Palette(state) => match state.on_key(key) {
                PaletteKey::Stay => close = false,
                PaletteKey::Close => {}
                PaletteKey::Run(action) => run = Some(action),
            },
        }
        if close {
            self.stack.pop();
        }
        match run {
            Some(action) => Keyed::Do(action),
            None => Keyed::Taken,
        }
    }
}

/// `text` cut at spaces into lines of at most `width` columns, keeping its indent; a blank row is one empty line.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let body = text.trim_start();
    let indent = &text[..text.len() - body.len()];
    let mut out: Vec<String> = Vec::new();
    for word in body.split_whitespace() {
        match out.last_mut() {
            Some(line) if RSpan::raw(&*line).width() + 1 + RSpan::raw(word).width() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            Some(_) => out.push(word.to_string()),
            None => out.push(format!("{indent}{word}")),
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Draws the top dialog centred in `area`, over a cleared rectangle; nothing when `area` is under 20 x 5.
pub fn draw(frame: &mut Frame, area: Rect, stack: &DialogStack) {
    let Some(dialog) = stack.top() else {
        return;
    };
    if area.width < 20 || area.height < 5 {
        return;
    }
    let width = area.width.min(64);
    let max_height = area.height.saturating_sub(2).max(5);
    let title = match dialog {
        Dialog::Notice { title, .. } => title.as_str(),
        Dialog::Palette(_) => "Commands",
    };
    let height = match dialog {
        Dialog::Notice { rows, .. } => {
            let inner = usize::from(width - 2);
            let rows: usize = rows.iter().map(|row| wrap(row, inner).len()).sum();
            (rows as u16 + 2).clamp(5, max_height)
        }
        Dialog::Palette(_) => max_height,
    };
    let centring = (area.height - height) / 2;
    let at = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + centring,
        width,
        height,
    );
    frame.render_widget(Clear, at);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(title);
    let inner = block.inner(at);
    frame.render_widget(block, at);
    match dialog {
        Dialog::Notice { rows, .. } => {
            let lines: Vec<RLine<'static>> = rows
                .iter()
                .flat_map(|row| wrap(row, usize::from(inner.width)))
                .map(RLine::from)
                .collect();
            frame.render_widget(Paragraph::new(Text::from(lines)), inner);
        }
        Dialog::Palette(state) => {
            let rows = state.rows(inner.width, inner.height);
            frame.render_widget(Paragraph::new(Text::from(rows)), inner);
        }
    }
}