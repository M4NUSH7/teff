//! The modal editor a menu key's `prompt`, or a row's own prompt, opens over the table.
//! It never reads or writes the chat draft; the menu hides the draft and gives it back.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::MenuPrompt;

use super::menu::MenuState;
use super::palette;
use crate::transcript::Style;

// [SOT:menu:editor] the editor over a menu: text with a cursor and a selection, or a ring of choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Editor {
    pub key: String,
    pub label: String,
    /// The text being edited; with `choices`, the choice shown.
    pub text: String,
    /// The cursor, in characters; with `choices`, the index of the choice shown.
    pub cursor: usize,
    /// The whole text is selected: the first printable key or paste replaces it.
    pub selected: bool,
    pub secret: bool,
    pub choices: Vec<String>,
}

/// What a key did to the editor.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Cancel,
    Submit(String),
}

/// `{cell:N}` in a prompt's label or initial text stands for the selected row's Nth cell.
fn expand(menu: &MenuState, initial: &str) -> String {
    let mut out = initial.to_owned();
    if let Some(row) = menu.selected_row() {
        for (i, cell) in row.cells.iter().enumerate() {
            out = out.replace(&format!("{{cell:{i}}}"), cell);
        }
    }
    out
}

/// The editor for `prompt`, opened by `key`, with the selected row's cells filled in. A text
/// editor opens with its old value selected; a choice editor starts on the current value.
pub fn open(menu: &MenuState, key: &str, prompt: &MenuPrompt) -> Editor {
    let initial = expand(menu, &prompt.initial);
    let label = expand(menu, &prompt.label).trim_end().to_owned();
    let choices = prompt.choices.clone();
    if choices.is_empty() {
        return Editor {
            key: key.to_owned(),
            label,
            cursor: initial.chars().count(),
            selected: !initial.is_empty(),
            secret: prompt.secret,
            choices,
            text: initial,
        };
    }
    let at = choices.iter().position(|c| *c == initial).unwrap_or(0);
    Editor {
        key: key.to_owned(),
        label,
        text: choices[at].clone(),
        cursor: at,
        selected: false,
        secret: false,
        choices,
    }
}

fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

impl Editor {
    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// A printable key or a paste: replaces a selection, else inserts at the cursor.
    fn insert(&mut self, text: &str) {
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
        }
        let at = byte_at(&self.text, self.cursor);
        self.text.insert_str(at, text);
        self.cursor += text.chars().count();
    }

    fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selected = false;
    }

    /// Backspace or Delete: a selection goes whole, else one character.
    fn remove(&mut self, before: bool) {
        if self.selected {
            return self.clear();
        }
        let at = if before {
            if self.cursor == 0 {
                return;
            }
            self.cursor -= 1;
            self.cursor
        } else {
            self.cursor
        };
        if at < self.len() {
            let start = byte_at(&self.text, at);
            self.text.remove(start);
        }
    }

    fn cycle(&mut self, forward: bool) {
        let n = self.choices.len();
        self.cursor = if forward { (self.cursor + 1) % n } else { (self.cursor + n - 1) % n };
        self.text = self.choices[self.cursor].clone();
    }

    /// The text as drawn: one dot per character when secret.
    fn shown(&self) -> Vec<char> {
        if self.secret { vec!['\u{2022}'; self.len()] } else { self.text.chars().collect() }
    }
}

/// Moves a stepped prompt to its next field, keeping the editor open; `false` when it submits.
fn advance(e: &mut Editor) -> bool {
    match e.label.as_str() {
        "key name" if !e.secret => {
            let name = e.text.trim().to_owned();
            e.key = format!("key:{name}");
            e.secret = true;
            e.label = "API key (hidden)".into();
        }
        "Provider id" => {
            let id = e.text.trim().to_owned();
            e.key = format!("custom|{id}");
            e.label = "Base URL".into();
        }
        "Base URL" => {
            let url = e.text.trim().to_owned();
            let prefix = e.key.clone();
            e.key = format!("{prefix}|{url}");
            e.label = "Wire format".into();
        }
        "Wire format" => {
            let typed = e.text.trim();
            let format_name = if typed.is_empty() { "chat_completions" } else { typed };
            let prefix = e.key.clone();
            e.key = format!("{prefix}|{format_name}");
            e.secret = true;
            e.label = "API key (hidden)".into();
        }
        _ => return false,
    }
    e.text.clear();
    e.cursor = 0;
    e.selected = false;
    true
}

pub fn on_key(e: &mut Editor, key: KeyEvent) -> Outcome {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => return Outcome::Cancel,
        KeyCode::Enter => {
            if advance(e) {
                return Outcome::Continue;
            }
            return Outcome::Submit(e.text.clone());
        }
        _ => {}
    }
    if !e.choices.is_empty() {
        match key.code {
            KeyCode::Left => e.cycle(false),
            KeyCode::Right => e.cycle(true),
            _ => {}
        }
        return Outcome::Continue;
    }
    match key.code {
        KeyCode::Left => {
            e.selected = false;
            e.cursor = e.cursor.saturating_sub(1);
        }
        KeyCode::Right => {
            e.selected = false;
            e.cursor = (e.cursor + 1).min(e.len());
        }
        KeyCode::Home => {
            e.selected = false;
            e.cursor = 0;
        }
        KeyCode::End => {
            e.selected = false;
            e.cursor = e.len();
        }
        KeyCode::Backspace => e.remove(true),
        KeyCode::Delete => e.remove(false),
        KeyCode::Char('u') if ctrl => e.clear(),
        KeyCode::Char('a') if ctrl => {
            e.selected = false;
            e.cursor = 0;
        }
        KeyCode::Char('e') if ctrl => {
            e.selected = false;
            e.cursor = e.len();
        }
        KeyCode::Char(c) if !ctrl => e.insert(c.encode_utf8(&mut [0; 4])),
        _ => {}
    }
    Outcome::Continue
}

/// A paste at the cursor (or over the selection), line breaks removed; a choice editor ignores it.
pub fn paste(e: &mut Editor, text: &str) {
    if e.choices.is_empty() {
        e.insert(&text.replace(['\r', '\n'], ""));
    }
}

fn width_of(c: char) -> usize {
    RSpan::raw(c.to_string()).width()
}

/// Keeps the leading characters of `text` that fit in `width` columns.
fn clip(text: &str, width: usize) -> String {
    let mut used = 0;
    text.chars()
        .take_while(|c| {
            used += width_of(*c);
            used <= width
        })
        .collect()
}

/// The value line: the cursor as a reversed block, the selection reversed, scrolled so the
/// cursor stays inside `width` columns.
fn value_line(e: &Editor, width: usize) -> RLine<'static> {
    let chars = e.shown();
    let reverse = palette::style(Style::Reverse);
    if e.selected && chars.is_empty() {
        return RLine::from(RSpan::styled(" ", reverse));
    }
    // the cell after the last character is where the cursor sits at the end; a selection has none
    let tail = usize::from(!e.selected);
    let cells: Vec<char> = chars.iter().copied().chain(std::iter::repeat_n(' ', tail)).collect();
    let cursor = if e.selected { 0 } else { e.cursor.min(chars.len()) };
    let mut start = 0;
    while start < cursor && cells[start..=cursor].iter().map(|c| width_of(*c)).sum::<usize>() > width {
        start += 1;
    }
    let mut used = 0;
    let mut end = start;
    while end < cells.len() {
        used += width_of(cells[end]);
        if used > width && end > cursor {
            break;
        }
        end += 1;
    }
    let mut spans = Vec::new();
    for (i, c) in cells.iter().enumerate().take(end).skip(start) {
        let hot = e.selected || i == cursor;
        let text = c.to_string();
        spans.push(if hot { RSpan::styled(text, reverse) } else { RSpan::raw(text) });
    }
    RLine::from(spans)
}

/// The three rows that replace the table while the editor is open: the label, the value and a
/// hint, each clipped to `width`.
pub fn lines(e: &Editor, width: usize) -> Vec<RLine<'static>> {
    let label = RLine::from(RSpan::styled(clip(&e.label, width), palette::style(Style::Bold)));
    let (value, hint) = if e.choices.is_empty() {
        (value_line(e, width), "Enter saves, Esc cancels")
    } else {
        let shown = clip(&format!("< {} >", e.text), width);
        (RLine::from(RSpan::raw(shown)), "Left and Right change the value, Enter saves, Esc cancels")
    };
    let hint = RLine::from(RSpan::styled(clip(hint, width), palette::style(Style::Dim)));
    vec![label, value, hint]
}

/// The input row while the editor is open: none, so nothing is drawn on it.
pub fn input_row(_menu: &MenuState) -> Option<RLine<'static>> {
    None
}
