//! The command palette: a filtered list of the primary commands and the screen's own actions.

#![allow(dead_code, reason = "the full-frame screen opens the palette and runs its keys")]

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{CommandInfo, CommandKind};

use super::block::Action;
use super::dialog::Dialog;
use super::select::{pad, put};
use super::{overlay, palette};
use crate::transcript::Style;

/// Typed characters before skills and settings join the list, as in `complete.rs`.
const GATE: usize = 3;

/// One row of the palette: what it is called, a hint at the right and what it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub hint: String,
    pub action: Action,
}

/// What a key did to the palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteKey {
    Stay,
    Close,
    Run(Action),
}

// [SOT:tui:cmdpalette] the query, every item, the indexes of the items that match and the selected one
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteState {
    pub query: String,
    pub rows: Vec<Item>,
    pub shown: Vec<usize>,
    pub selected: usize,
}

/// The palette as a dialog over the commands the engine listed.
pub fn open(commands: &[CommandInfo]) -> Dialog {
    Dialog::Palette(PaletteState::new(commands))
}

/// The screen actions, in the order the palette lists them.
fn actions() -> Vec<Item> {
    [
        ("Find in transcript", "ctrl+f", Action::Find),
        ("Copy mode", "ctrl+y", Action::CopyMode),
        ("Scroll to top", "ctrl+home", Action::Top),
        ("Scroll to bottom", "ctrl+end", Action::Bottom),
        ("Cycle mode", "shift+tab", Action::Mode),
        ("Open a terminal", "", Action::Terminal),
        ("Activity", "ctrl+t", Action::Activity),
    ]
    .into_iter()
    .map(|(label, hint, action)| Item { label: label.to_owned(), hint: hint.to_owned(), action })
    .collect()
}

/// A primary command as a palette row: `/name` and its summary.
fn item_of(command: &CommandInfo) -> Item {
    Item {
        label: format!("/{}", command.name),
        hint: command.summary.clone(),
        action: Action::Slash(command.name.clone()),
    }
}

/// A skill or setting as a palette row: its kind names it, so the gate can hold it back.
fn extra_of(command: &CommandInfo) -> Item {
    let kind = if command.kind == CommandKind::Skill { "Skill" } else { "Settings" };
    Item {
        label: format!("{kind}: {}", command.name),
        hint: command.summary.clone(),
        action: Action::Slash(command.name.clone()),
    }
}

/// Whether the row is a skill or a setting, which show only after `GATE` characters.
fn gated(item: &Item) -> bool {
    item.label.starts_with("Skill: ") || item.label.starts_with("Settings: ")
}

/// Whether the characters of `needle` appear in `haystack` in order.
fn in_order(haystack: &str, needle: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|want| chars.any(|have| have == want))
}

/// Whether every word of `query` starts a word of the label or the hint, or the query runs in order.
fn hits(item: &Item, query: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    let mut words: Vec<String> = item.label.split_whitespace().map(str::to_lowercase).collect();
    words.extend(item.hint.split_whitespace().map(str::to_lowercase));
    let q = query.to_lowercase();
    q.split_whitespace().all(|w| words.iter().any(|word| word.starts_with(w)))
        || in_order(&item.label.to_lowercase(), &q)
}

/// `text` cut to `width` columns, ending in `…` when anything was cut.
fn fit(text: &str, width: usize) -> String {
    if RSpan::raw(text).width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut left = width.saturating_sub(1);
    for ch in text.chars() {
        let w = RSpan::raw(ch.to_string()).width();
        if w > left {
            break;
        }
        left -= w;
        out.push(ch);
    }
    if width > 0 {
        out.push('\u{2026}');
    }
    out
}

/// `> {query}` and the cursor block, cut so the block fits.
fn query_row(query: &str, width: usize) -> RLine<'static> {
    let mut spans = vec![RSpan::raw(fit(&format!("> {query}"), width.saturating_sub(1)))];
    spans.push(RSpan::styled(" ", palette::style(Style::Reverse)));
    RLine::from(spans)
}

/// `{label}` left with the hint right-aligned dim; the whole row reversed when selected.
fn item_row(item: &Item, width: usize, selected: bool) -> RLine<'static> {
    let label = fit(&item.label, width);
    let label_w = RSpan::raw(label.as_str()).width();
    let room = width.saturating_sub(label_w + 1);
    let hint = if room == 0 { String::new() } else { fit(&item.hint, room) };
    let hint_w = RSpan::raw(hint.as_str()).width();
    let mut spans = vec![RSpan::raw(label)];
    if hint_w > 0 {
        spans.push(RSpan::raw(" ".repeat(width - label_w - hint_w)));
        spans.push(RSpan::styled(hint, palette::style(Style::Dim)));
    }
    if selected {
        let reverse = palette::style(Style::Reverse);
        spans = spans.into_iter().map(|s| RSpan::styled(s.content, s.style.patch(reverse))).collect();
    }
    RLine::from(spans)
}

/// `{n} of {total}` in the dim style.
fn footer_row(shown: usize, total: usize, width: usize) -> RLine<'static> {
    RLine::from(RSpan::styled(fit(&format!("{shown} of {total}"), width), palette::style(Style::Dim)))
}

impl PaletteState {
    pub fn new(commands: &[CommandInfo]) -> PaletteState {
        let mut rows = actions();
        rows.extend(commands.iter().filter(|c| c.kind == CommandKind::Command && !c.hidden).map(item_of));
        rows.extend(
            commands
                .iter()
                .filter(|c| matches!(c.kind, CommandKind::Skill | CommandKind::Setting) && !c.hidden)
                .map(extra_of),
        );
        let mut state = PaletteState { rows, ..PaletteState::default() };
        state.refresh();
        state
    }

    /// Enter runs the selected item and Esc closes; typing filters and the arrows move.
    pub fn on_key(&mut self, key: KeyEvent) -> PaletteKey {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // ctrl or alt alone is a chord; ctrl with alt is AltGr, which types a character
            KeyCode::Char(_) if ctrl != alt => PaletteKey::Stay,
            KeyCode::Char(c) if !c.is_control() => {
                self.query.push(c);
                self.selected = 0;
                self.refresh();
                PaletteKey::Stay
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                self.refresh();
                PaletteKey::Stay
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                PaletteKey::Stay
            }
            KeyCode::Down => {
                self.selected = (self.selected + 1).min(self.shown.len().saturating_sub(1));
                PaletteKey::Stay
            }
            KeyCode::Enter => self
                .shown
                .get(self.selected)
                .and_then(|i| self.rows.get(*i))
                .map_or(PaletteKey::Close, |item| PaletteKey::Run(item.action.clone())),
            KeyCode::Esc => PaletteKey::Close,
            _ => PaletteKey::Stay,
        }
    }

    /// The matches for the query, skills and settings only past the gate; `selected` stays in range.
    fn refresh(&mut self) {
        let gate = self.query.chars().count() >= GATE;
        let shown: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, item)| (gate || !gated(item)) && hits(item, &self.query))
            .map(|(i, _)| i)
            .collect();
        self.shown = shown;
        if self.selected >= self.shown.len() {
            self.selected = self.shown.len().saturating_sub(1);
        }
    }

    /// The query row, the matches windowed around `selected` and the footer, cut to the area.
    pub fn rows(&self, width: u16, height: u16) -> Vec<RLine<'static>> {
        let width = usize::from(width);
        let height = usize::from(height);
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let mut out = vec![query_row(&self.query, width)];
        let item_rows = height.saturating_sub(2);
        let start = self.selected.saturating_sub(item_rows.saturating_sub(1));
        for (at, &i) in self.shown.iter().enumerate().skip(start).take(item_rows) {
            if let Some(item) = self.rows.get(i) {
                out.push(item_row(item, width, at == self.selected));
            }
        }
        if height >= 2 {
            out.push(footer_row(self.shown.len(), self.rows.len(), width));
        }
        out.truncate(height);
        out
    }
}

/// A line of the palette's list.
enum Slot {
    Head(&'static str),
    Blank,
    Item(usize),
}

/// The heading an item stands under while nothing is typed.
fn group_of(item: &Item) -> &'static str {
    if gated(item) {
        "Skills and settings"
    } else if matches!(item.action, Action::Slash(_)) {
        "Commands"
    } else {
        "Screen"
    }
}

/// Draws the palette on the overlay surface in `area`: the search row, the groups and the count.
pub fn draw(frame: &mut Frame, area: Rect, state: &PaletteState) {
    if area.width < 24 || area.height < 8 {
        return;
    }
    let gap = usize::from(area.height >= 22);
    let width = area.width.saturating_sub(4).min(64);
    let inner = overlay::surface(frame, area, "Commands", width, area.height.saturating_sub(2));
    let text_w = usize::from(inner.width);
    put(frame, inner, 0, 0, overlay::field(&state.query, "type to search", inner.width));
    let list_h = usize::from(inner.height).saturating_sub(2 + gap).max(1);

    let mut slots = Vec::new();
    let mut last: Option<&str> = None;
    for (pos, &i) in state.shown.iter().enumerate() {
        if let Some(item) = state.rows.get(i) {
            if state.query.is_empty() {
                let group = group_of(item);
                if last != Some(group) {
                    if !slots.is_empty() {
                        slots.push(Slot::Blank);
                    }
                    slots.push(Slot::Head(group));
                    last = Some(group);
                }
            }
            slots.push(Slot::Item(pos));
        }
    }
    let at = slots.iter().position(|s| matches!(s, Slot::Item(pos) if *pos == state.selected)).unwrap_or(0);
    let top = if at < list_h { 0 } else { at + 1 - list_h };
    let dim = palette::style(Style::Dim);
    for (n, slot) in slots.iter().skip(top).take(list_h).enumerate() {
        let y = 1 + gap + n;
        match slot {
            Slot::Blank => {}
            Slot::Head(name) => {
                let head = RSpan::styled((*name).to_owned(), dim.add_modifier(Modifier::BOLD));
                put(frame, inner, y, 0, RLine::from(head));
            }
            Slot::Item(pos) => {
                let Some(item) = state.shown.get(*pos).and_then(|i| state.rows.get(*i)) else {
                    continue;
                };
                let right = vec![RSpan::styled(pad(&item.hint, 18), dim)];
                let line = overlay::row(vec![RSpan::raw(item.label.clone())], right, inner.width + 2, *pos == state.selected);
                put(frame, inner, y, 2, line);
            }
        }
    }
    let count = footer_row(state.shown.len(), state.rows.len(), text_w);
    put(frame, inner, 1 + gap + list_h, 0, count);
}
