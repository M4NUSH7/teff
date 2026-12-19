//! The menu overlay: one surface, a search row, tabs, groups, marks and one set of keys for every menu.

#![allow(dead_code, reason = "the full screen draws the menus through it")]

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::Paragraph;
use teff_core::commands::MODEL_COLUMNS;
use teff_core::protocol::{ControlKind, MenuKey, MenuPrompt, MenuRow, Op, RowMark, StatsView};

use super::controls::{self, ControlKey};
use super::marks::Mark;
use super::menu::{MenuState, Reaction};
use super::parts::{self, Cell as PCell, Grid, Value};
use super::space::{self, Panel, Size};
use super::theme::Token;
use super::view::width_of;
use super::{menu_editor, menu_empty, menu_search, overlay, palette, stats_view};
use crate::transcript::Style;

/// The fewest list rows a menu with tabs keeps.
const MAX_LIST: usize = 10;
/// The most rows the help of a row takes under the list.
const HELP_MAX: usize = 4;
/// Rows the editor takes under the list: the label and the value.
const EDIT_ROWS: usize = 2;
/// A column that would get fewer columns than this is left out of the rows and stands in the reading box.
const MIN_COL: usize = 6;

/// What the overlay keeps between keys and frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectState {
    /// The text typed in the search row.
    pub query: String,
    /// A slider moved and not saved: the row key and the stop it stands on.
    pub moved: Option<(String, usize)>,
    /// The key of a removal pressed once, waiting for its second press.
    pub armed: Option<String>,
    /// The first row shown.
    pub top: usize,
    /// The row each tab had selected: the tab's command line and the row key.
    pub cursors: Vec<(String, String)>,
    /// The answer to a save, shown in the overlay for a few seconds.
    pub note: Option<String>,
    /// The answer in `note` is a refusal: its lines are what, why and what is allowed.
    pub refused: bool,
    /// The reader of the chosen row is open: the first line it shows.
    pub reader: Option<usize>,
    /// The list rows that showed in the last frame: the Page keys move by them.
    pub page: std::cell::Cell<usize>,
    /// The furthest the reader scrolls in the last frame.
    pub reader_max: std::cell::Cell<usize>,
    /// The furthest a menu without a chosen row scrolls in the last frame.
    pub scroll_max: std::cell::Cell<usize>,
}

impl SelectState {
    /// Puts the cursor back on the row the open tab of `menu` had when it was left.
    pub fn put_back(&self, menu: &mut MenuState) {
        let Some(tab) = menu.tabs.get(menu.tab) else { return };
        let Some((_, key)) = self.cursors.iter().find(|(run, _)| *run == tab.run) else { return };
        if let Some(at) = menu.rows.iter().position(|r| r.key == *key) {
            menu.selected = at;
        }
    }
}

/// One line of the list.
enum Entry {
    Head(String),
    Blank,
    Row(usize),
    Add(usize),
    Note(String),
}

// ---- what is listed ----

/// The query in use: the engine's for a menu with a search, else the one typed here.
fn query_of<'a>(state: &'a SelectState, menu: &'a MenuState) -> &'a str {
    menu.search.as_deref().unwrap_or(state.query.as_str())
}

/// A menu whose keys are only `y`, `n` and `esc` is a question.
fn is_question(menu: &MenuState) -> bool {
    !menu.keys.is_empty()
        && menu.keys.iter().any(|k| k.key == "y" || k.key == "n")
        && menu.keys.iter().all(|k| matches!(k.key.as_str(), "y" | "n" | "esc"))
}

/// The keys of help have no chosen row: no bar, no tint, and the arrows scroll the list.
fn scrolls(menu: &MenuState) -> bool {
    menu.id == "screen-help-keys"
}

/// The word before `tab` in the key row: what the tab moves between, from the menu or its tab names.
fn tab_word(menu: &MenuState) -> &'static str {
    let named = |label: &str| menu.tabs.iter().any(|t| t.label == label);
    if menu.id == "settings" || named("Essentials") {
        "group"
    } else if menu.id == "models" || menu.id == "model" || named("Lead") {
        "role"
    } else if named("Session") && named("Everything") {
        "scope"
    } else {
        "next"
    }
}

/// Moves the first line of a list that has no chosen row.
fn scroll(state: &mut SelectState, code: KeyCode) {
    let page = state.page.get().max(1);
    let max = state.scroll_max.get();
    let at = state.top.min(max);
    state.top = match code {
        KeyCode::Up => at.saturating_sub(1),
        KeyCode::Down => (at + 1).min(max),
        KeyCode::PageUp => at.saturating_sub(page),
        KeyCode::PageDown => (at + page).min(max),
        KeyCode::Home => 0,
        _ => max,
    };
}

/// A prompt that works on the selected row names a cell of it.
fn needs_row(prompt: &MenuPrompt) -> bool {
    prompt.label.contains("{cell") || prompt.initial.contains("{cell")
}

/// The keys with a prompt that needs no row: each is also the last rows of the list.
fn adds(menu: &MenuState) -> Vec<&MenuKey> {
    if menu.rows.is_empty() && menu.empty.is_some() {
        return Vec::new();
    }
    menu.keys.iter().filter(|k| k.prompt.as_ref().is_some_and(|p| !needs_row(p))).collect()
}

/// The rows in the order of their groups, each group where it first appears.
fn grouped(menu: &MenuState) -> Vec<usize> {
    let mut order: Vec<Option<&str>> = Vec::new();
    for row in &menu.rows {
        let group = row.group.as_deref();
        if !order.contains(&group) {
            order.push(group);
        }
    }
    let mut out = Vec::with_capacity(menu.rows.len());
    for group in &order {
        for (i, row) in menu.rows.iter().enumerate() {
            if row.group.as_deref() == *group {
                out.push(i);
            }
        }
    }
    out
}

/// Whether the letters of `needle` appear in `hay` in order.
fn in_order(hay: &str, needle: &str) -> bool {
    let mut chars = hay.chars();
    needle.chars().all(|want| chars.any(|have| have == want))
}

/// How well `row` fits the lower-case query `q`: lower is better, `None` is no match.
fn rank(row: &MenuRow, q: &str) -> Option<u8> {
    let first = row.cells.first().map(|c| c.to_lowercase()).unwrap_or_default();
    if first.starts_with(q) {
        return Some(0);
    }
    if first.split_whitespace().any(|word| word.starts_with(q)) {
        return Some(1);
    }
    if first.contains(q) {
        return Some(2);
    }
    let others: Vec<String> = row
        .cells
        .iter()
        .skip(1)
        .chain(row.group.iter())
        .chain(row.hint.iter())
        .map(|text| text.to_lowercase())
        .collect();
    if others.iter().any(|text| text.contains(q)) {
        return Some(3);
    }
    let all = std::iter::once(first).chain(others).collect::<Vec<_>>().join(" ");
    in_order(&all, q).then_some(4)
}

// [SOT:tui:select-filter] the indexes into `menu.rows` shown for the query: grouped when none, ranked when typed
pub fn shown(menu: &MenuState, state: &SelectState) -> Vec<usize> {
    if menu.search.is_some() || state.query.is_empty() {
        return grouped(menu);
    }
    let q = state.query.to_lowercase();
    let mut found: Vec<(u8, usize)> = menu
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| rank(row, &q).map(|r| (r, i)))
        .collect();
    if found.iter().any(|(r, _)| *r < 4) {
        found.retain(|(r, _)| *r < 4);
    }
    found.sort_by_key(|(r, _)| *r);
    found.into_iter().map(|(_, i)| i).collect()
}

/// What the cursor can stand on: the shown rows, then the add rows while nothing is typed.
fn slots(menu: &MenuState, state: &SelectState) -> Vec<usize> {
    let mut out = shown(menu, state);
    if query_of(state, menu).is_empty() {
        out.extend((0..adds(menu).len()).map(|k| menu.rows.len() + k));
    }
    out
}

/// The lines of the list for the query: headings, rows, add rows or the no-match line.
fn entries(menu: &MenuState, state: &SelectState) -> Vec<Entry> {
    let query = query_of(state, menu);
    let shown = shown(menu, state);
    let heads = query.is_empty() && menu.rows.iter().any(|r| r.group.is_some());
    let mut out = Vec::new();
    let mut current: Option<Option<&str>> = None;
    for &i in &shown {
        let group = menu.rows[i].group.as_deref();
        if heads && current != Some(group) {
            if !out.is_empty() {
                out.push(Entry::Blank);
            }
            if let Some(name) = group {
                out.push(Entry::Head(name.to_owned()));
            }
            current = Some(group);
        }
        out.push(Entry::Row(i));
    }
    if query.is_empty() {
        out.extend((0..adds(menu).len()).map(Entry::Add));
    } else if shown.is_empty() {
        out.push(Entry::Note(format!("No match for \"{query}\"")));
    }
    out
}

// ---- keys ----

fn reaction(menu: &MenuState, key: &str, input: Option<String>) -> Reaction {
    Reaction {
        op: Some(Op::MenuAction {
            menu: menu.id.clone(),
            row: menu.selected_row().map(|r| r.key.clone()),
            key: key.to_owned(),
            input,
        }),
        close: false,
    }
}

/// A label that removes something: its key needs two presses.
fn destructive(label: &str) -> bool {
    label.split_whitespace().next().is_some_and(|word| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        ["delete", "remove", "clear", "disconnect"].contains(&word.as_str())
    })
}

/// The stop a slider stands on: the moved one of this row, else the saved one.
fn stop_at(state: &SelectState, row: &MenuRow) -> Option<usize> {
    let saved = row.control.as_ref().and_then(|c| c.current);
    state.moved.as_ref().filter(|(key, _)| *key == row.key).map(|(_, at)| *at).or(saved)
}

/// A search that matches nothing: row keys act on no row.
fn no_match(state: &SelectState, menu: &MenuState) -> bool {
    menu.search.is_none() && !state.query.is_empty() && shown(menu, state).is_empty()
}

/// The cursor goes to the first shown slot after the query changed.
fn first_slot(state: &mut SelectState, menu: &mut MenuState) {
    if let Some(first) = slots(menu, state).first() {
        menu.selected = *first;
    }
    state.top = 0;
}

/// A listed key: open its prompt, ask a second time for a removal, or send it.
fn fire(state: &mut SelectState, menu: &mut MenuState, name: &str, armed: Option<String>) -> Reaction {
    if !menu_empty::allows(menu, name) || no_match(state, menu) {
        return Reaction::default();
    }
    let both = |k: &MenuKey| k.key == "left/right" && (name == "left" || name == "right");
    let Some(listed) = menu.keys.iter().find(|k| k.key == name || both(k)).cloned() else {
        return Reaction::default();
    };
    if let Some(prompt) = listed.prompt {
        if needs_row(&prompt) && menu.selected_row().is_none() {
            return Reaction::default();
        }
        let editor = menu_editor::open(menu, &listed.key, &prompt);
        menu.editor = Some(editor);
        return Reaction::default();
    }
    if destructive(&listed.label) && !is_question(menu) && armed.as_deref() != Some(name) {
        state.armed = Some(name.to_owned());
        return Reaction::default();
    }
    reaction(menu, name, None)
}

/// Left, Right, Enter and Space on a row with a control.
fn control_key(state: &mut SelectState, menu: &mut MenuState, key: KeyEvent) -> Option<Reaction> {
    let row = menu.selected_row()?;
    let control = row.control.clone()?;
    let row_key = row.key.clone();
    let at = stop_at(state, row);
    match controls::on_key(&control, at, key) {
        // enter on a slider that was not moved sends nothing and opens no editor
        ControlKey::Pass => (key.code == KeyCode::Enter && control.kind == ControlKind::Slider).then(Reaction::default),
        ControlKey::Move(stop) => {
            state.moved = Some((row_key, stop));
            Some(Reaction::default())
        }
        ControlKey::Save(value) => {
            state.moved = None;
            Some(reaction(menu, &control.key, Some(value)))
        }
        ControlKey::Type => Some(Reaction::default()),
        ControlKey::Back => {
            state.moved = None;
            Some(Reaction::default())
        }
    }
}

/// Enter on the selected slot: a control, the row's prompt, an add row or the listed `enter` key.
fn enter(state: &mut SelectState, menu: &mut MenuState, key: KeyEvent, armed: Option<String>) -> Reaction {
    if no_match(state, menu) {
        return Reaction::default();
    }
    if let Some(done) = control_key(state, menu, key) {
        return done;
    }
    if let Some(prompt) = menu.selected_row().and_then(|r| r.prompt.clone()) {
        let editor = menu_editor::open(menu, "enter", &prompt);
        menu.editor = Some(editor);
        return Reaction::default();
    }
    if menu.selected >= menu.rows.len() && !adds(menu).is_empty() {
        let at = menu.selected - menu.rows.len();
        let add = adds(menu).get(at).and_then(|k| k.prompt.clone().map(|p| (k.key.clone(), p)));
        if let Some((name, prompt)) = add {
            let editor = menu_editor::open(menu, &name, &prompt);
            menu.editor = Some(editor);
        }
        return Reaction::default();
    }
    fire(state, menu, "enter", armed)
}

/// Moves the cursor over the slots; Up and Down wrap, Page keys and Home and End stop at the ends.
fn navigate(state: &SelectState, menu: &mut MenuState, code: KeyCode) {
    let page = match state.page.get() {
        0 => usize::from(space::MIN_LIST),
        n => n,
    };
    let slots = slots(menu, state);
    let n = slots.len();
    if n == 0 {
        return;
    }
    let at = slots.iter().position(|s| *s == menu.selected);
    let to = match code {
        KeyCode::Up => at.map_or(n - 1, |p| (p + n - 1) % n),
        KeyCode::Down => at.map_or(0, |p| (p + 1) % n),
        KeyCode::PageUp => at.unwrap_or(0).saturating_sub(page),
        KeyCode::PageDown => (at.unwrap_or(0) + page).min(n - 1),
        KeyCode::Home => 0,
        KeyCode::End => n - 1,
        _ => return,
    };
    menu.selected = slots[to];
}

/// Tab and shift+tab: the command of the next tab, and the row this tab had selected is kept.
fn change_tab(state: &mut SelectState, menu: &MenuState, back: bool) -> Reaction {
    if let (Some(tab), Some(row)) = (menu.tabs.get(menu.tab), menu.selected_row()) {
        state.cursors.retain(|(run, _)| *run != tab.run);
        state.cursors.push((tab.run.clone(), row.key.clone()));
    }
    Reaction { op: menu_search::tab_command(&menu.tabs, menu.tab, back), close: false }
}

/// Clears the typed query of the screen's own search.
fn clear_query(state: &mut SelectState, menu: &mut MenuState) {
    state.query.clear();
    first_slot(state, menu);
}

/// What `key` does to the overlay and the menu under it.
pub fn on_key(state: &mut SelectState, menu: &mut MenuState, key: KeyEvent) -> Reaction {
    if key.kind != KeyEventKind::Release {
        state.note = None;
        state.refused = false;
    }
    let reaction = handle(state, menu, key);
    // a stop that was moved and not saved goes when the cursor leaves its row
    if let Some((row, _)) = &state.moved
        && menu.selected_row().map(|r| &r.key) != Some(row)
    {
        state.moved = None;
    }
    reaction
}

/// A key while the reader shows the whole text of the chosen row: the arrows scroll, enter edits, esc goes back.
fn reader_key(state: &mut SelectState, menu: &mut MenuState, key: KeyEvent, at: usize) -> Reaction {
    let page = state.page.get().max(1);
    let max = state.reader_max.get();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let to = match key.code {
        KeyCode::Esc => {
            state.reader = None;
            return Reaction::default();
        }
        KeyCode::Char('o') if ctrl => {
            state.reader = None;
            return Reaction::default();
        }
        KeyCode::Enter => {
            if let Some(prompt) = menu.selected_row().and_then(|r| r.prompt.clone()) {
                let editor = menu_editor::open(menu, "enter", &prompt);
                menu.editor = Some(editor);
                state.reader = None;
            }
            return Reaction::default();
        }
        KeyCode::Up => at.saturating_sub(1),
        KeyCode::Down => at + 1,
        KeyCode::PageUp => at.saturating_sub(page),
        KeyCode::PageDown => at + page,
        KeyCode::Home => 0,
        KeyCode::End => max,
        _ => return Reaction::default(),
    };
    state.reader = Some(to.min(max));
    Reaction::default()
}

fn handle(state: &mut SelectState, menu: &mut MenuState, key: KeyEvent) -> Reaction {
    if key.kind == KeyEventKind::Release {
        return Reaction::default();
    }
    if menu.editor.is_some() {
        state.armed = None;
        return menu.on_key(key);
    }
    if let Some(at) = state.reader {
        state.armed = None;
        return reader_key(state, menu, key, at);
    }
    let armed = state.armed.take();
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let engine = menu.search.is_some();
    if ctrl && !alt && key.code == KeyCode::Char('o') && !menu.keys.iter().any(|k| k.key == "o") {
        if menu.selected_row().is_some() {
            state.reader = Some(0);
            state.reader_max.set(0);
        }
        return Reaction::default();
    }

    if key.code == KeyCode::Esc {
        if state.moved.take().is_some() || armed.is_some() {
            return Reaction::default();
        }
        if engine && let Some(done) = menu_search::on_overlay_key(menu, key) {
            return done;
        }
        return Reaction { op: reaction(menu, "esc", None).op, close: true };
    }
    if let Some(name) = menu_search::chord(key, |n| menu.keys.iter().any(|k| k.key == n)) {
        return fire(state, menu, &name, armed);
    }
    if ctrl && !alt && key.code == KeyCode::Char('u') {
        if engine {
            return menu_search::on_overlay_key(menu, key).unwrap_or_default();
        }
        if !state.query.is_empty() {
            clear_query(state, menu);
        }
        return Reaction::default();
    }
    if ctrl != alt {
        return Reaction::default();
    }
    if is_question(menu) {
        if let KeyCode::Char(c @ ('y' | 'n')) = key.code
            && menu.keys.iter().any(|k| k.key.len() == 1 && k.key.starts_with(c))
        {
            return reaction(menu, &c.to_string(), None);
        }
        if matches!(key.code, KeyCode::Up | KeyCode::Down) {
            navigate(state, menu, key.code);
        }
        return Reaction::default();
    }
    match key.code {
        KeyCode::Tab | KeyCode::BackTab if !menu.tabs.is_empty() => {
            return change_tab(state, menu, key.code == KeyCode::BackTab);
        }
        KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End => {
            if scrolls(menu) && state.query.is_empty() {
                scroll(state, key.code);
            } else {
                navigate(state, menu, key.code);
            }
            return Reaction::default();
        }
        KeyCode::Enter => return enter(state, menu, key, armed),
        KeyCode::Tab if !engine && menu_search::lists(menu, "tab") => return fire(state, menu, "tab", armed),
        KeyCode::Left | KeyCode::Right => {
            if let Some(done) = control_key(state, menu, key) {
                return done;
            }
            let name = if key.code == KeyCode::Left { "left" } else { "right" };
            if !engine && menu_search::lists(menu, name) {
                return fire(state, menu, name, armed);
            }
        }
        _ => {}
    }
    let empty = query_of(state, menu).is_empty();
    if key.code == KeyCode::Char(' ') && empty {
        if let Some(done) = control_key(state, menu, key) {
            return done;
        }
        return if menu_search::lists(menu, "space") {
            fire(state, menu, "space", armed)
        } else {
            Reaction::default()
        };
    }
    if engine {
        return menu_search::on_overlay_key(menu, key).unwrap_or_default();
    }
    match key.code {
        KeyCode::Char(c) if !c.is_control() => {
            state.query.push(c);
            first_slot(state, menu);
        }
        KeyCode::Backspace if state.query.pop().is_some() => first_slot(state, menu),
        _ => {}
    }
    Reaction::default()
}


// ---- drawing ----

fn dim() -> ratatui::style::Style {
    palette::style(Style::Dim)
}

/// `text` cut to `width` columns, ending in `\u{2026}` when anything was cut.
pub(super) fn clip(text: &str, width: usize) -> String {
    if width_of(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = width_of(c.encode_utf8(&mut [0u8; 4]));
        if used + w > width - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('\u{2026}');
    out
}

/// `text` cut or padded to exactly `width` columns.
pub(super) fn pad(text: &str, width: usize) -> String {
    let mut out = clip(text, width);
    let used = width_of(&out);
    out.push_str(&" ".repeat(width.saturating_sub(used)));
    out
}

/// Draws `line` on row `y` of `inner`, starting `back` columns to the left of it.
pub(super) fn put(frame: &mut Frame, inner: Rect, y: usize, back: u16, line: RLine<'static>) {
    if y >= usize::from(inner.height) {
        return;
    }
    let row = inner.y + u16::try_from(y).unwrap_or(0);
    let x = inner.x.saturating_sub(back);
    frame.render_widget(Paragraph::new(line), Rect::new(x, row, inner.width + back, 1));
}

/// Draws `line` on row `y` of `panel`, from the panel's first column.
fn put_row(frame: &mut Frame, panel: Rect, y: usize, line: RLine<'static>) {
    if y >= usize::from(panel.height) {
        return;
    }
    let row = panel.y + u16::try_from(y).unwrap_or(0);
    frame.render_widget(Paragraph::new(line), Rect::new(panel.x, row, panel.width, 1));
}

/// `line` with the inset of the panel in front of it.
fn indent(line: RLine<'static>) -> RLine<'static> {
    let mut spans = vec![RSpan::raw(" ".repeat(usize::from(space::IN)))];
    spans.extend(line.spans);
    RLine::from(spans)
}

fn indented(spans: Vec<RSpan<'static>>) -> RLine<'static> {
    indent(RLine::from(spans))
}

/// What stands at the right of a row.
enum Right {
    Nothing,
    Column(String),
    Hint(String),
}

impl Right {
    fn value(&self) -> Value<'_> {
        match self {
            Right::Nothing => Value::Empty,
            Right::Column(text) => Value::Column(text),
            Right::Hint(text) => Value::Hint(text),
        }
    }
}

/// A menu of text for the eye: its second column wraps instead of being shortened.
fn is_text_menu(menu: &MenuState) -> bool {
    menu.id.starts_with("screen-") && menu.rows.iter().all(|r| r.control.is_none())
}

/// Blank columns kept after the longest key of the keys of help, on top of the gap between cells.
fn key_room(menu: &MenuState) -> usize {
    usize::from(scrolls(menu))
}

/// A row of a text menu: its sentences wrap and are never cut.
fn wraps(menu: &MenuState, row: &MenuRow) -> bool {
    is_text_menu(menu) && row.control.is_none()
}

/// The texts of the label of `row` and what stands at its right (a control's custom value, a hint, or the last cell).
fn split_row(row: &MenuRow, query_active: bool) -> (Vec<String>, Right) {
    if row.control.is_some() {
        let value = row.cells.get(1).cloned().map_or(Right::Nothing, Right::Column);
        return (row.cells.iter().take(1).cloned().collect(), value);
    }
    let hint = row.hint.clone().or_else(|| row.group.clone().filter(|_| query_active));
    if let Some(hint) = hint {
        return (row.cells.clone(), Right::Hint(hint));
    }
    match row.cells.split_last() {
        Some((last, label)) if !label.is_empty() => (label.to_vec(), Right::Column(last.clone())),
        _ => (row.cells.clone(), Right::Nothing),
    }
}

/// The mark of a row: a change shows before the state it is in.
fn mark_of(row: &MenuRow) -> Option<Mark> {
    if row.changed {
        return Some(Mark::Changed);
    }
    // a toggle says on or off itself: no tick beside it
    let toggled = row.control.as_ref().is_some_and(|c| c.kind == ControlKind::Toggle);
    match row.mark {
        RowMark::On if toggled => None,
        RowMark::On => Some(Mark::Chosen),
        RowMark::Warn => Some(Mark::Refused),
        RowMark::Fail => Some(Mark::Failed),
        _ => None,
    }
}

/// The whole text of a row, as the reading box and the reader show it.
fn whole_text(menu: &MenuState, row: &MenuRow, query_active: bool) -> String {
    if is_model_row(menu, row) {
        let hint = row.hint.as_deref().filter(|h| !h.is_empty());
        // under price heads the prices stay in the row, and the box is prose so that none of its rows has columns
        if menu.columns == MODEL_COLUMNS {
            return hint.map_or_else(|| row.cells[0].clone(), |h| format!("{}, {h}", row.cells[0]));
        }
        if row.cells[1].is_empty() && row.cells[2].is_empty() && hint.is_none() {
            return row.cells[0].clone();
        }
        let hint = hint.map(|h| format!("   {h}")).unwrap_or_default();
        return format!("{}\n  {}   {:>2}{hint}", row.cells[0], row.cells[1], row.cells[2]);
    }
    let mut all = row.cells.clone();
    all.extend(row.hint.clone().or_else(|| row.group.clone().filter(|_| query_active)).filter(|h| !h.is_empty()));
    all.join(" ".repeat(usize::from(space::CELL)).as_str())
}

/// A row of the list of models: a name, a window and a price, and no control.
fn is_model_row(menu: &MenuState, row: &MenuRow) -> bool {
    lists_models(menu) && row.control.is_none() && row.cells.len() == 3
}

/// The menu is the list of models or a picker with its columns.
fn lists_models(menu: &MenuState) -> bool {
    menu.id == "models" || menu.columns == MODEL_COLUMNS
}

/// The heads of the three columns, when the menu names its columns as a list of models does.
fn price_heads(menu: &MenuState, table: Option<(usize, usize, usize)>, width: usize) -> Option<RLine<'static>> {
    let (name, input, output) = table.filter(|_| menu.columns == MODEL_COLUMNS)?;
    let cells = [
        PCell::dim(parts::cut_end(MODEL_COLUMNS[0], name).text).padded(name),
        PCell::dim(right_aligned(MODEL_COLUMNS[1], input)),
        PCell::dim(right_aligned(MODEL_COLUMNS[2], output)),
    ];
    Some(parts::list_row(&cells, None, Value::Empty, None, false, Grid::new(width)).line)
}

/// The widths of the name, the window and the price of the list of models: the window and the price keep their room at the right edge, the name takes the rest.
fn model_table(menu: &MenuState, shown: &[usize], tw: usize) -> Option<(usize, usize, usize)> {
    if !lists_models(menu) {
        return None;
    }
    let rows: Vec<&MenuRow> = shown.iter().map(|&i| &menu.rows[i]).filter(|r| is_model_row(menu, r)).collect();
    if rows.is_empty() {
        return None;
    }
    let head = |at: usize| if menu.columns == MODEL_COLUMNS { width_of(MODEL_COLUMNS[at]) } else { 0 };
    let window = rows.iter().map(|r| width_of(&r.cells[1])).max().unwrap_or(0).max(head(1));
    let price = rows.iter().map(|r| width_of(&r.cells[2])).max().unwrap_or(0).max(2).max(head(2));
    let gap = usize::from(space::CELL);
    Some((tw.saturating_sub(2 * gap + window + price).max(1), window, price))
}

/// `text` right-aligned in `cols` columns.
fn right_aligned(text: &str, cols: usize) -> String {
    format!("{}{text}", " ".repeat(cols.saturating_sub(width_of(text))))
}

/// The cells of a row of the list of models; true when the name was cut.
fn model_cells(row: &MenuRow, (name, window, price): (usize, usize, usize), chosen: bool) -> (Vec<PCell>, bool) {
    let fit = parts::cut_middle(&row.cells[0], name);
    let cells = vec![
        name_cell(row, &fit.text, chosen).padded(name),
        PCell::dim(right_aligned(&row.cells[1], window)),
        PCell::dim(right_aligned(&row.cells[2], price)),
    ];
    (cells, fit.shortened)
}

/// The columns the rows of a list share.
struct Cols {
    /// The width of the first cell of a row with more cells.
    first: usize,
    /// The widths of the cells between the first cell and the value.
    mids: Vec<usize>,
    /// The longest label of a row that has a value or a control.
    longest: usize,
    /// The list has no controls and a value is wider than its column: the last cell stands flush right.
    flush: bool,
    /// The list of models: the widths of the name, the window and the price, which stand at the right edge.
    table: Option<(usize, usize, usize)>,
}

/// The columns of the rows: the label is whole before any other cell gets room, then the value, then the rest.
fn columns(menu: &MenuState, shown: &[usize], query_active: bool, tw: usize) -> Cols {
    if let Some(table) = model_table(menu, shown, tw) {
        return Cols { first: table.0, mids: Vec::new(), longest: 0, flush: false, table: Some(table) };
    }
    let has_controls = menu.rows.iter().any(|r| r.control.is_some());
    let gap = usize::from(space::CELL);
    let mut first = 0;
    let mut mids: Vec<usize> = Vec::new();
    let mut widest_value = 0;
    let mut valued = false;
    for &i in shown {
        let row = &menu.rows[i];
        if wraps(menu, row) {
            if row.cells.len() > 1 {
                first = first.max(row.cells.first().map_or(0, |c| width_of(c)) + key_room(menu));
            }
            continue;
        }
        let (label, right) = split_row(row, query_active);
        first = first.max(label.first().map_or(0, |c| width_of(c)));
        for (k, cell) in label.iter().skip(1).enumerate() {
            if mids.len() <= k {
                mids.push(0);
            }
            mids[k] = mids[k].max(width_of(cell));
        }
        if let Right::Column(value) = &right {
            widest_value = widest_value.max(width_of(value));
        }
        valued |= row.control.is_some() || matches!(right, Right::Column(_));
    }
    let first = parts::first_col(first, tw);
    let natural = first + mids.iter().map(|m| gap + m).sum::<usize>();
    let flush = !has_controls && valued && widest_value > space::value_w(tw, natural);
    // the room of the cells of a label: all of the text area, less the value column when there is one
    let room = if valued && !flush { tw.saturating_sub(space::value_w(tw, natural) + 2) } else { tw };
    let first = first.min(room.max(1));
    let mut kept: Vec<usize> = Vec::new();
    let mut used = first;
    for natural_width in &mids {
        let avail = room.saturating_sub(used + gap);
        if avail < MIN_COL {
            break;
        }
        let width = (*natural_width).min(avail);
        kept.push(width);
        used += gap + width;
    }
    let mut longest = 0;
    for &i in shown {
        let row = &menu.rows[i];
        if wraps(menu, row) {
            continue;
        }
        let (label, right) = split_row(row, query_active);
        if row.control.is_none() && !(matches!(right, Right::Column(_)) && !flush) {
            continue;
        }
        let cells = label.len().min(1 + kept.len());
        let width = if cells > 1 {
            first + (1..cells).map(|k| gap + kept.get(k - 1).copied().unwrap_or(0)).sum::<usize>()
        } else {
            label.first().map_or(0, |c| width_of(c))
        };
        longest = longest.max(width);
    }
    Cols { first, mids: kept, longest, flush, table: None }
}

/// The first cell of a row: plain, or dim for a row that only reads.
fn name_cell(row: &MenuRow, text: &str, chosen: bool) -> PCell {
    if row.dim && !chosen { PCell::dim(text) } else { PCell::plain(text) }
}

/// The cells of the label of a row in the columns of the list; true when a cell was cut or left out.
fn label_cells(row: &MenuRow, label: &[String], cols: &Cols, chosen: bool) -> (Vec<PCell>, bool) {
    let count = label.len().min(1 + cols.mids.len());
    let mut cut = label.iter().skip(count).any(|c| !c.is_empty());
    let mut out = Vec::with_capacity(count);
    for (k, text) in label.iter().take(count).enumerate() {
        if count == 1 {
            out.push(name_cell(row, text, chosen));
            continue;
        }
        let room = if k == 0 { cols.first } else { cols.mids.get(k - 1).copied().unwrap_or(0) };
        // a name is shortened in the middle, any other cell at its end
        let fit = if k == 0 { parts::cut_middle(text, room) } else { parts::cut_end(text, room) };
        cut |= fit.shortened;
        let cell = if k == 0 { name_cell(row, &fit.text, chosen) } else { PCell::dim(fit.text) };
        out.push(cell.padded(room));
    }
    (out, cut)
}

/// What stands at the right of a row after the label: cut or left out when it does not fit; true then.
fn fit_right(right: Right, label_w: usize, tw: usize) -> (Right, bool) {
    match right {
        Right::Hint(text) => {
            let room = tw.saturating_sub(label_w + usize::from(space::CELL));
            if width_of(&text) <= room {
                (Right::Hint(text), false)
            } else if room >= MIN_COL {
                (Right::Hint(parts::cut_end(&text, room).text), true)
            } else {
                (Right::Nothing, true)
            }
        }
        other => (other, false),
    }
}

/// The lines of a row of a text menu: the first cell, then the rest wrapped; a sentence alone wraps over the whole width.
fn text_lines(row: &MenuRow, cols: &Cols, grid: Grid, chosen: bool, mark: Option<Mark>) -> Vec<RLine<'static>> {
    let first = row.cells.first().map_or("", String::as_str);
    let mut rest = row.cells.get(1..).unwrap_or(&[]).join(" ");
    if let Some(hint) = row.hint.as_deref().filter(|h| !h.is_empty()) {
        if !rest.is_empty() {
            rest.push_str("  ");
        }
        rest.push_str(hint);
    }
    if rest.is_empty() {
        return parts::wrap_at(first, grid.tw().max(1))
            .into_iter()
            .enumerate()
            .map(|(n, piece)| {
                let cells = [name_cell(row, &piece, chosen)];
                parts::list_row(&cells, None, Value::Empty, if n == 0 { mark } else { None }, chosen, grid).line
            })
            .collect();
    }
    let room = grid.tw().saturating_sub(cols.first + usize::from(space::CELL)).max(1);
    parts::wrap_at(&rest, room)
        .into_iter()
        .enumerate()
        .map(|(n, piece)| {
            let lead = if n == 0 { name_cell(row, first, chosen) } else { PCell::plain("") };
            let cells = [lead.padded(cols.first), PCell::dim(piece)];
            parts::list_row(&cells, None, Value::Empty, if n == 0 { mark } else { None }, chosen, grid).line
        })
        .collect()
}

/// The lines of the list for one state, and what the frame needs to know about them.
#[derive(Default)]
struct Listing {
    lines: Vec<RLine<'static>>,
    /// The line each row that the cursor can stand on starts on.
    starts: Vec<usize>,
    /// The first line of the chosen row and the one after its last.
    chosen: Option<(usize, usize)>,
    /// A text of some row was shortened.
    cut: bool,
    /// A text of the chosen row was shortened.
    cut_chosen: bool,
    /// The whole text of the chosen row.
    text: Option<String>,
}

// [SOT:tui:menu-row] the lines of the list: every row in the columns of the table, built by `parts::list_row`
fn listing(menu: &MenuState, state: &SelectState, cols: &Cols, width: usize) -> Listing {
    let grid = Grid::new(width).with_longest(cols.longest);
    let query_active = !query_of(state, menu).is_empty();
    let add_keys = adds(menu);
    let mut out = Listing::default();
    for entry in entries(menu, state) {
        match entry {
            Entry::Head(name) => {
                let look = parts::style(Token::Dim).add_modifier(Modifier::BOLD);
                out.lines.push(indented(vec![RSpan::styled(name, look)]));
            }
            Entry::Blank => out.lines.push(RLine::default()),
            Entry::Note(text) => out.lines.push(indented(vec![RSpan::styled(text, parts::style(Token::Dim))])),
            Entry::Add(k) => {
                let label = add_keys.get(k).map_or("", |key| key.label.as_str());
                let chosen = menu.rows.len() + k == menu.selected;
                let cells = [PCell::plain(format!("+ {label}"))];
                let start = out.lines.len();
                out.lines.push(parts::list_row(&cells, None, Value::Empty, None, chosen, grid).line);
                out.starts.push(start);
                if chosen {
                    out.chosen = Some((start, start + 1));
                }
            }
            Entry::Row(i) => {
                let row = &menu.rows[i];
                let chosen = i == menu.selected;
                let start = out.lines.len();
                let mark = mark_of(row);
                let cut = if wraps(menu, row) {
                    out.lines.extend(text_lines(row, cols, grid, chosen, mark));
                    false
                } else if let Some(table) = cols.table.filter(|_| is_model_row(menu, row)) {
                    // the model in use is the cursor's place and carries no tick
                    let (cells, name_cut) = model_cells(row, table, chosen);
                    out.lines.push(parts::list_row(&cells, None, Value::Empty, mark.filter(|m| !matches!(m, Mark::Chosen)), chosen, grid).line);
                    name_cut
                } else {
                    let (label, right) = split_row(row, query_active);
                    let right = match right {
                        Right::Column(text) if cols.flush => Right::Hint(text),
                        other => other,
                    };
                    let (cells, label_cut) = label_cells(row, &label, cols, chosen);
                    let label_w = if cells.len() > 1 {
                        cols.first + cols.mids.iter().take(cells.len() - 1).map(|m| usize::from(space::CELL) + m).sum::<usize>()
                    } else {
                        label.first().map_or(0, |c| width_of(c))
                    };
                    // a name alone gives way to its hint; a label of several cells stays whole and the hint takes the rest
                    let (right, hint_cut) = if cells.len() > 1 || cols.flush { fit_right(right, label_w, grid.tw()) } else { (right, false) };
                    let control = row.control.as_ref().map(|c| (c, stop_at(state, row)));
                    let shown = parts::list_row(&cells, control, right.value(), mark, chosen, grid);
                    out.lines.push(shown.line);
                    shown.shortened || label_cut || hint_cut
                };
                out.starts.push(start);
                out.cut |= cut;
                if chosen {
                    out.chosen = Some((start, out.lines.len()));
                    out.cut_chosen = cut;
                    out.text = Some(whole_text(menu, row, query_active));
                }
            }
        }
    }
    out
}

/// The first line of the list that shows, so that the whole chosen row is in view.
fn window_top(chosen: Option<(usize, usize)>, height: usize) -> usize {
    match chosen {
        Some((start, end)) if end > height => (end - height).min(start),
        _ => 0,
    }
}

/// The key row: the word and then the key, for what the chosen row can do.
fn key_list(menu: &MenuState, state: &SelectState, cut: bool) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = Vec::new();
    if let Some(editor) = &menu.editor {
        if !editor.choices.is_empty() {
            list.push(("change".to_owned(), "\u{2190}/\u{2192}".to_owned()));
        }
        list.push(("save".to_owned(), "enter".to_owned()));
        list.push(("cancel".to_owned(), "esc".to_owned()));
        return list;
    }
    if is_question(menu) {
        for k in menu.keys.iter().filter(|k| k.key != "esc") {
            list.push((k.label.clone(), k.key.clone()));
        }
    } else if menu.selected >= menu.rows.len() && !scrolls(menu) {
        let at = menu.selected - menu.rows.len();
        if let Some(add) = adds(menu).get(at) {
            list.push((add.label.clone(), "enter".to_owned()));
        }
        if !menu.tabs.is_empty() {
            list.push((tab_word(menu).to_owned(), "tab".to_owned()));
        }
    } else {
        let row = menu.selected_row();
        if let Some(row) = row {
            if state.moved.as_ref().is_some_and(|(key, _)| *key == row.key) {
                list.push(("undo".to_owned(), "esc".to_owned()));
            }
            if row.control.is_some() {
                list.push(("change".to_owned(), "\u{2190}/\u{2192}".to_owned()));
            } else if row.prompt.is_some() && !menu_search::lists(menu, "enter") {
                list.push(("edit".to_owned(), "enter".to_owned()));
            }
        }
        let controlled = row.is_some_and(|r| r.control.is_some());
        let skip = |k: &MenuKey| {
            matches!(k.key.as_str(), "esc" | "left" | "right" | "left/right")
                || (k.key == "tab" && !menu.tabs.is_empty())
                // `change ←/→` already says it: enter on a control is not a second `change`
                || (controlled && k.key == "enter" && k.label == "change")
                || !menu_empty::allows(menu, &k.key)
                || (row.is_none() && k.prompt.as_ref().is_some_and(needs_row))
        };
        // the action of the row comes before the word for `tab`: `use enter   role tab`
        let first = menu.keys.iter().position(|k| !menu.tabs.is_empty() && k.key == "enter" && !skip(k));
        if let Some(k) = first.map(|at| &menu.keys[at]) {
            list.push((k.label.clone(), menu_search::chord_label(&k.key)));
        }
        if !menu.tabs.is_empty() {
            list.push((tab_word(menu).to_owned(), "tab".to_owned()));
        }
        if scrolls(menu) {
            list.push(("scroll".to_owned(), "\u{2191}/\u{2193}".to_owned()));
        }
        for (at, k) in menu.keys.iter().enumerate() {
            if first != Some(at) && !skip(k) {
                list.push((k.label.clone(), menu_search::chord_label(&k.key)));
            }
        }
        if cut {
            list.push(("read all".to_owned(), "ctrl+o".to_owned()));
        }
    }
    list
}

fn pairs(list: &[(String, String)]) -> Vec<(&str, &str)> {
    list.iter().map(|(word, key)| (word.as_str(), key.as_str())).collect()
}

/// The help of the chosen row: a custom value says so, a slider names its recommended stop, else the row's help or the footer.
fn help_text(menu: &MenuState, state: &SelectState) -> Option<String> {
    match menu.selected_row() {
        Some(row) => row_help(menu, row, state),
        None => footer_text(menu),
    }
}

/// The footer of the menu as a sentence for a person.
fn footer_text(menu: &MenuState) -> Option<String> {
    menu.footer.as_deref().and_then(|f| plain_help(f, ""))
}

/// The help of `row`, in the words of a person.
fn row_help(menu: &MenuState, row: &MenuRow, state: &SelectState) -> Option<String> {
    let help = row.help.as_deref().and_then(|h| plain_help(h, &row.key));
    if let Some(control) = &row.control {
        let at = stop_at(state, row);
        if at.is_none() && control.current.is_none() && help.is_some() {
            return help;
        }
        let note = controls::note(control, at);
        if !note.is_empty() {
            return Some(note);
        }
    }
    help.or_else(|| footer_text(menu))
}

/// A word of the file and not of the person: lower-case words joined by dots and underscores, like `workflow.preset`.
fn is_raw_key(part: &str) -> bool {
    let part = part.trim();
    let file = [".toml", ".json", ".md", ".rs", ".txt"].iter().any(|ext| part.ends_with(ext));
    part.contains('.')
        && !part.ends_with('.')
        && !file
        && part.starts_with(|c: char| c.is_ascii_lowercase())
        && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '*' | '-'))
}

/// The help of a row without the key of the setting, its choices in brackets and the stored text.
fn plain_help(text: &str, key: &str) -> Option<String> {
    let mut text = text.trim().to_owned();
    if let Some(at) = text.find(" - stored ") {
        text.truncate(at);
    }
    while let Some(open) = text.find(" [") {
        let Some(len) = text[open..].find(']') else { break };
        let inner = &text[open + 2..open + len];
        if !(inner.contains('|') || inner.contains(',')) {
            break;
        }
        text.replace_range(open..=open + len, "");
    }
    let kept: Vec<&str> = text.split(" - ").filter(|part| *part != key && !is_raw_key(part)).collect();
    let text = kept.join(" - ");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The answer to the last save, one line for each of its parts.
fn note_lines(state: &SelectState, tw: usize) -> Vec<String> {
    state.note.as_deref().map(|n| n.split('\n').flat_map(|l| parts::wrap_at(l, tw)).collect()).unwrap_or_default()
}

/// Whether a key of the menu or a row of it opens an editor.
fn editable(menu: &MenuState) -> bool {
    menu.rows.iter().any(|r| r.prompt.is_some()) || menu.keys.iter().any(|k| k.prompt.is_some())
}

/// The blank rows and the title above the first part of a panel.
fn head(size: Size) -> usize {
    let title = 1;
    if overlay::compact(size) { title } else { usize::from(space::PAD) + title + usize::from(space::BETWEEN) }
}

/// The padding row under the key row.
fn foot_pad(size: Size) -> usize {
    if overlay::compact(size) { 0 } else { usize::from(space::PAD) }
}

/// The width a row asks of a panel that grows: its label, then its hint or value.
fn longest_row(menu: &MenuState) -> usize {
    let gap = usize::from(space::CELL);
    menu.rows
        .iter()
        .filter(|row| !wraps(menu, row))
        .map(|row| {
            let (label, right) = split_row(row, false);
            let joined = label.iter().map(|c| width_of(c)).sum::<usize>() + gap * label.len().saturating_sub(1);
            match right {
                Right::Hint(hint) => joined + gap + width_of(&hint),
                Right::Column(value) => joined + gap + width_of(&value),
                Right::Nothing => joined,
            }
        })
        .max()
        .unwrap_or(0)
}

/// The rows under the list: the editor, a removal waiting, the answer to a save, the reading box or the help.
fn foot_lines(menu: &MenuState, state: &SelectState, list: &Listing, note: &[String], size: Size, width: usize, rows: usize) -> Vec<RLine<'static>> {
    let tw = width.saturating_sub(2 * usize::from(space::IN));
    if let Some(editor) = &menu.editor {
        let mut out = vec![indented(vec![RSpan::styled(clip(&editor.label, tw), dim())])];
        if let Some(value) = menu_editor::lines(editor, tw).into_iter().nth(1) {
            out.push(indent(value));
        }
        return out;
    }
    if let Some(name) = &state.armed {
        let label = menu.keys.iter().find(|k| k.key == *name).map_or("", |k| k.label.as_str());
        let text = format!("press {} again to {label}", menu_search::chord_label(name));
        return vec![indented(vec![RSpan::styled(clip(&text, tw), palette::style(Style::Warn))])];
    }
    if !note.is_empty() {
        let token = if state.refused { Token::Err } else { Token::Ok };
        return note.iter().map(|line| indented(vec![RSpan::styled(line.clone(), parts::style(token))])).collect();
    }
    if let Some(pieces) = two_row_name(menu, list, size, tw) {
        return pieces.iter().flat_map(|piece| parts::reading_box(piece, width, size)).collect();
    }
    // [SOT:tui:reading-box] a shortened text of the chosen row stands whole under the list, on the raised ground
    if list.cut_chosen
        && let Some(text) = &list.text
    {
        return parts::reading_box(text, width, size);
    }
    let Some(text) = help_text(menu, state) else {
        return Vec::new();
    };
    let mut wrapped = parts::wrap_at(&text, tw);
    if wrapped.len() > rows {
        wrapped.truncate(rows);
        if let Some(last) = wrapped.last_mut() {
            while width_of(last) + 1 > tw && last.pop().is_some() {}
            last.push(parts::ELLIPSIS);
        }
    }
    wrapped.into_iter().map(|l| indented(vec![RSpan::styled(l, parts::style(Token::Dim))])).collect()
}

/// The two rows of a cut model name in a tiny screen, whose box has one row; the second is taken from the `+N more` row.
fn two_row_name(menu: &MenuState, list: &Listing, size: Size, tw: usize) -> Option<Vec<String>> {
    let row = menu.selected_row().filter(|row| size.tiny() && list.cut_chosen && is_model_row(menu, row))?;
    let pieces = parts::wrap_at(&row.cells[0], tw);
    (pieces.len() == 2).then_some(pieces)
}

/// The rows kept for the reading box: all of them when a row is shortened; in the list of models only the rows the chosen name needs.
fn read_rows(menu: &MenuState, plan: &Listing, size: Size, tw: usize) -> usize {
    let most = usize::from(size.read_box());
    if !plan.cut {
        return 0;
    }
    if !menu.rows.iter().any(|row| is_model_row(menu, row)) {
        return most;
    }
    let wrap_w = if size.tiny() { tw } else { tw.saturating_sub(2) };
    plan.text.as_deref().filter(|_| plan.cut_chosen).map_or(0, |text| parts::wrap_at(text, wrap_w).len().min(most))
}

/// The rows the longest help of any row needs at `tw` columns: one in most menus.
fn help_height(menu: &MenuState, tw: usize) -> usize {
    let calm = SelectState::default();
    // the keys of help have no help line: they reserve no row for one
    let mut most = usize::from(!scrolls(menu));
    for row in &menu.rows {
        let own = row.help.as_deref().and_then(|h| plain_help(h, &row.key));
        for text in [row_help(menu, row, &calm), own].into_iter().flatten() {
            most = most.max(parts::wrap_at(&text, tw).len());
        }
    }
    if let Some(text) = footer_text(menu) {
        most = most.max(parts::wrap_at(&text, tw).len());
    }
    most.min(HELP_MAX)
}

// [SOT:tui:select] draws the menu as one panel in `area`: title, tabs, search, groups and rows, reading box or help, keys
pub fn draw(frame: &mut Frame, area: Rect, menu: &MenuState, state: &SelectState) {
    if area.width < 24 || area.height < 8 {
        overlay::too_small(frame, area, menu);
        return;
    }
    // a list that only scrolls has no chosen row: nothing stands selected
    let looked;
    let menu = if scrolls(menu) {
        looked = MenuState { selected: usize::MAX, ..menu.clone() };
        &looked
    } else {
        menu
    };
    let size = Size::of(area.width, area.height);
    let gap = usize::from(size.menu_gap());
    let question = is_question(menu);
    let has_tabs = !menu.tabs.is_empty();
    let has_controls = menu.rows.iter().any(|r| r.control.is_some());
    // controls and the settings take the widest panel; other tabbed menus a wide list; every panel grows to its longest row
    let panel_w = if has_controls || menu.id == "settings" {
        size.panel_w(Panel::Settings)
    } else if has_tabs {
        size.panel_grown(Panel::WideList, longest_row(menu))
    } else {
        size.panel_grown(Panel::Small, longest_row(menu))
    };
    let width = usize::from(panel_w);
    let tw = width.saturating_sub(2 * usize::from(space::IN));

    if let Some(at) = state.reader {
        draw_reader(frame, area, menu, state, size, panel_w, at);
        return;
    }

    // the list for the whole menu fixes the columns and the height; the typed query only filters what shows
    let whole = SelectState { query: String::new(), ..state.clone() };
    let query_active = !query_of(&whole, menu).is_empty();
    let cols = columns(menu, &shown(menu, &whole), query_active, tw);
    let plan = listing(menu, &whole, &cols, width);
    let live = (!state.query.is_empty()).then(|| listing(menu, state, &cols, width));
    let main = live.as_ref().unwrap_or(&plan);
    let empty = menu_empty::lines(menu, tw);

    let want = match &empty {
        Some(lines) => lines.len().saturating_sub(1),
        None => plan.lines.len(),
    };
    // the list is as high as the open tab needs, and at least `MAX_LIST` rows with tabs
    let list_want = (if has_tabs { want.max(MAX_LIST) } else { want }).max(1);
    let help_rows = help_height(menu, tw);
    let note = note_lines(state, tw);
    let foot_free = menu.editor.is_none() && state.armed.is_none() && note.is_empty();
    let name_rows = two_row_name(menu, main, size, tw).filter(|_| foot_free);
    let read_rows = name_rows.as_ref().map_or_else(|| read_rows(menu, &plan, size, tw), Vec::len);
    let edit_rows = if editable(menu) && !has_tabs { EDIT_ROWS } else { 0 };
    let foot_rows = help_rows.max(read_rows).max(edit_rows).max(note.len());
    // the editor of a tabbed menu takes its rows from the list, so that the panel keeps its height
    let foot_now = if menu.editor.is_some() { foot_rows.max(EDIT_ROWS) } else { foot_rows };
    let foot_gap = if foot_rows > 0 { gap } else { 0 };
    let tabs_rows = if has_tabs { 1 + gap } else { 0 };
    // a question and the keys of help, which only scroll, have no search row
    let searchable = !question && !scrolls(menu) && !menu.asks_for_a_name();
    let search_rows = if searchable { 1 + gap } else { 0 };
    let heads = price_heads(menu, cols.table, width);
    let head_rows = usize::from(heads.is_some());
    let fixed = |after: usize| head(size) + tabs_rows + search_rows + head_rows + after + foot_rows + foot_gap + 1 + foot_pad(size);
    let cap = usize::from(size.panel_h(u16::MAX));
    let after = if fixed(gap) + list_want > cap { gap.max(1) } else { gap };
    // the second row of a long name takes the row of `+N more`, so that five list rows stay
    let borrowed = name_rows.is_some() && after > 0;
    let after = after - usize::from(borrowed);
    let panel = overlay::panel(frame, area, &menu.title, panel_w, u16::try_from(fixed(after) + list_want).unwrap_or(u16::MAX));
    let h = usize::from(panel.height);
    let list_h = h.saturating_sub(fixed(after) + (foot_now - foot_rows)).max(1);

    let mut y = head(size);
    if has_tabs {
        let open = query_of(state, menu).is_empty().then_some(menu.tab);
        put_row(frame, panel, y, indent(overlay::tabs(&menu.tabs, open, u16::try_from(tw).unwrap_or(u16::MAX))));
        y += tabs_rows;
    }
    if searchable {
        let hint = if menu.search_hint.is_empty() { menu_search::HINT } else { menu.search_hint.as_str() };
        let field = overlay::field(query_of(state, menu), hint, u16::try_from(tw).unwrap_or(u16::MAX));
        put_row(frame, panel, y, indent(field));
        y += search_rows;
    }
    if let Some(line) = heads {
        put_row(frame, panel, y, line);
        y += head_rows;
    }

    // the list
    let mut moved_more = 0;
    if let Some(lines) = empty {
        for (n, line) in lines.into_iter().skip(1).take(list_h).enumerate() {
            put_row(frame, panel, y + n, indent(line));
        }
    } else {
        let top = if scrolls(menu) {
            let most = main.lines.len().saturating_sub(list_h);
            state.scroll_max.set(most);
            state.top.min(most)
        } else {
            window_top(main.chosen, list_h)
        };
        for (n, line) in main.lines.iter().skip(top).take(list_h).enumerate() {
            put_row(frame, panel, y + n, line.clone());
        }
        let below = main.starts.iter().filter(|&&start| start >= top + list_h).count();
        if borrowed {
            moved_more = below;
        } else if below > 0 {
            put_row(frame, panel, y + list_h, indent(parts::more(below)));
        }
        state.page.set(main.starts.iter().filter(|&&start| start >= top && start < top + list_h).count());
    }

    // the rows under the list, then the keys
    let keys_at = h.saturating_sub(foot_pad(size) + 1);
    let foot_at = keys_at.saturating_sub(foot_gap + foot_now);
    for (n, line) in foot_lines(menu, state, main, &note, size, width, foot_now).into_iter().take(foot_now).enumerate() {
        put_row(frame, panel, foot_at + n, line);
    }
    // `+N more` stands at the right of the second row of the name, when the name leaves it room
    if moved_more > 0 && let Some(last) = name_rows.as_ref().and_then(|rows| rows.last()) {
        let more = parts::more(moved_more);
        let more_w = more.width();
        if width_of(last) + usize::from(space::CELL) + more_w <= tw && foot_at + 1 < h {
            let x = panel.x + space::IN + u16::try_from(tw - more_w).unwrap_or(0);
            let row = panel.y + u16::try_from(foot_at + 1).unwrap_or(0);
            frame.render_widget(Paragraph::new(more), Rect::new(x, row, u16::try_from(more_w).unwrap_or(0), 1));
        }
    }
    let keys = key_list(menu, state, main.cut_chosen);
    put_row(frame, panel, keys_at, indent(parts::keys_row(&pairs(&keys), tw)));
}

/// The reader: the whole text of the chosen row over the panel, scrolled from line `at`.
fn draw_reader(frame: &mut Frame, area: Rect, menu: &MenuState, state: &SelectState, size: Size, panel_w: u16, at: usize) {
    let panel = overlay::panel(frame, area, &menu.title, panel_w, u16::MAX);
    let h = usize::from(panel.height);
    let tw = usize::from(panel_w).saturating_sub(2 * usize::from(space::IN));
    let gap = usize::from(size.menu_gap());
    let keys_at = h.saturating_sub(foot_pad(size) + 1);
    let top = head(size);
    let view = keys_at.saturating_sub(top + gap).max(1);
    let query_active = !query_of(state, menu).is_empty();
    let text = menu.selected_row().map(|row| whole_text(menu, row, query_active)).unwrap_or_default();
    let lines = parts::reader(&text, usize::from(panel_w));
    let max = lines.len().saturating_sub(view);
    state.reader_max.set(max);
    state.page.set(view);
    for (n, line) in lines.into_iter().skip(at.min(max)).take(view).enumerate() {
        put_row(frame, panel, top + n, line);
    }
    let mut keys = vec![("scroll".to_owned(), "\u{2191}/\u{2193}".to_owned())];
    if menu.selected_row().is_some_and(|r| r.prompt.is_some()) {
        keys.push(("edit".to_owned(), "enter".to_owned()));
    }
    keys.push(("back".to_owned(), "esc".to_owned()));
    put_row(frame, panel, keys_at, indent(parts::keys_row(&pairs(&keys), tw)));
}

/// The keys of the stats screen: the scope first, the period, then the listed keys.
fn stats_keys(view: &StatsView) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = Vec::new();
    if !view.tabs.is_empty() {
        list.push(("scope".to_owned(), "tab".to_owned()));
    }
    if view.period.is_some() {
        list.push(("period".to_owned(), "\u{2190}/\u{2192}".to_owned()));
    }
    for k in view.keys.iter().filter(|k| k.key != "esc") {
        list.push((k.label.clone(), menu_search::chord_label(&k.key)));
    }
    list
}

/// The title of the stats panel that has a bar.
const CONTEXT_TITLE: &str = "Context and cost";
/// The spend rows the panel with a bar shows, by their label in lower case.
const PANEL_SPEND: [&str; 3] = ["this session", "budget of a run", "read from the cache"];

/// The view the panel with a bar draws: the context, and under `Spend` only the rows of the picture.
fn panel_view(view: &StatsView) -> StatsView {
    let mut keep = true;
    let mut spend = false;
    let lines = view
        .lines
        .iter()
        .filter(|l| {
            if l.section {
                spend = l.key == "spend";
                keep = spend || l.key == "context";
                return keep;
            }
            keep && (!spend || PANEL_SPEND.contains(&l.label.to_lowercase().as_str()))
        })
        .cloned()
        .collect();
    StatsView { title: CONTEXT_TITLE.to_owned(), lines, ..view.clone() }
}

/// The stats screen with a bar: the bar, its legend and the spend; a list that does not fit ends in `+N more`.
fn draw_stats_bar(frame: &mut Frame, area: Rect, view: &StatsView, size: Size) {
    let view = &panel_view(view);
    let gap = usize::from(size.menu_gap());
    let has_tabs = !view.tabs.is_empty();
    let panel_w = size.panel_w(Panel::WideList);
    let tw = usize::from(panel_w).saturating_sub(2 * usize::from(space::IN));
    let (body, picked) = stats_view::body(view, u16::try_from(tw).unwrap_or(u16::MAX), true);
    let tabs_rows = if has_tabs { 1 + gap } else { 0 };
    let fixed = head(size) + tabs_rows + gap + 1 + foot_pad(size);
    let cap = usize::from(size.panel_h(u16::MAX));
    let list_h = body.len().min(cap.saturating_sub(fixed)).max(1);
    let panel = overlay::panel(frame, area, &view.title, panel_w, u16::try_from(fixed + list_h).unwrap_or(u16::MAX));
    let inner = Rect::new(panel.x + space::IN, panel.y, u16::try_from(tw).unwrap_or(0), panel.height);

    let mut y = head(size);
    if has_tabs {
        put(frame, inner, y, 0, overlay::tabs(&view.tabs, Some(view.tab), inner.width));
        y += tabs_rows;
    }
    // a list that does not fit gives its last row to `+N more`
    let shown = if body.len() > list_h { list_h.saturating_sub(1) } else { list_h };
    // nothing is picked until an arrow key moves: the panel opens on the bar
    let at = if view.selected.is_some() { picked.unwrap_or(0) } else { 0 };
    let top = if at < shown { 0 } else { at + 1 - shown };
    for (n, line) in body.iter().skip(top).take(shown).enumerate() {
        put(frame, inner, y + n, 2, line.clone());
    }
    let below = body.len().saturating_sub(top + shown);
    if below > 0 {
        put(frame, inner, y + shown, 0, parts::more(below));
    }
    let keys_at = usize::from(panel.height).saturating_sub(foot_pad(size) + 1);
    put(frame, inner, keys_at, 0, parts::keys_row(&pairs(&stats_keys(view)), tw));
}

/// Draws the stats screen as an overlay in `area`.
pub fn draw_stats(frame: &mut Frame, area: Rect, view: &StatsView) {
    if area.width < 24 || area.height < 8 {
        return;
    }
    let size = Size::of(area.width, area.height);
    if !view.bar.is_empty() {
        draw_stats_bar(frame, area, view, size);
        return;
    }
    let gap = usize::from(size.menu_gap());
    let has_tabs = !view.tabs.is_empty();
    let period = view.period.as_ref();
    let panel = size.panel_w(Panel::Settings);
    let foot = parts::wrap_at(&view.footer, usize::from(panel.min(area.width)).saturating_sub(8).max(1));
    let fixed = (if has_tabs { 1 + gap } else { 0 }) + gap + usize::from(period.is_some()) + 1 + foot.len();
    let cap = usize::from(area.height.saturating_sub(6)).saturating_sub(fixed).max(1);
    let (body, picked) = stats_view::body(view, panel.saturating_sub(8), true);
    let list_h = body.len().clamp(1, MAX_LIST.max(cap)).min(cap);
    let rows = u16::try_from(fixed + list_h + 4).unwrap_or(u16::MAX);
    let inner = overlay::surface(frame, area, &view.title, panel, rows.min(area.height.saturating_sub(2)));
    let width = usize::from(inner.width);

    let mut y = 0;
    if has_tabs {
        put(frame, inner, y, 0, overlay::tabs(&view.tabs, Some(view.tab), inner.width));
        y += 1 + gap;
    }
    let at = picked.unwrap_or(0);
    let top = if at < list_h { 0 } else { at + 1 - list_h };
    for (n, line) in body.into_iter().skip(top).take(list_h).enumerate() {
        put(frame, inner, y + n, 2, line);
    }
    y += list_h + gap;
    if let Some(control) = period {
        let line = RLine::from(controls::spans(control, control.current, true, inner.width));
        put(frame, inner, y, 0, line);
        y += 1;
    }
    for piece in &foot {
        put(frame, inner, y, 0, RLine::from(RSpan::styled(piece.clone(), dim())));
        y += 1;
    }
    let list = stats_keys(view);
    put(frame, inner, y, 0, parts::keys_row(&pairs(&list), width));
}

#[cfg(test)]
mod as_in_the_picture {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Style as RStyle;
    use teff_core::protocol::{BarPart, Control, ControlStop, MenuTab, StatsSpan, StatsTone, StatsViewLine};

    use super::*;
    use crate::tui::theme;

    fn plain_row(key: &str, cells: &[&str]) -> MenuRow {
        MenuRow { key: key.to_owned(), cells: cells.iter().map(|c| (*c).to_owned()).collect(), ..MenuRow::default() }
    }

    fn key_of(key: &str, label: &str) -> MenuKey {
        MenuKey { key: key.to_owned(), label: label.to_owned(), prompt: None }
    }

    fn menu_of(id: &str, rows: Vec<MenuRow>, keys: Vec<MenuKey>) -> MenuState {
        MenuState {
            id: id.to_owned(),
            title: "Menu".to_owned(),
            columns: Vec::new(),
            rows,
            keys,
            footer: None,
            selected: 0,
            editor: None,
            search: None,
            search_hint: String::new(),
            pending: Vec::new(),
            empty: None,
            tabs: Vec::new(),
            tab: 0,
        }
    }

    fn tabs_of(labels: &[&str]) -> Vec<MenuTab> {
        labels.iter().map(|l| MenuTab { label: (*l).to_owned(), run: format!("open {l}") }).collect()
    }

    fn stop(value: &str, label: &str) -> ControlStop {
        ControlStop { value: value.to_owned(), label: label.to_owned() }
    }

    fn toggle(on: bool) -> Control {
        Control {
            kind: ControlKind::Toggle,
            stops: vec![stop("true", "on"), stop("false", "off")],
            current: Some(usize::from(!on)),
            recommended: None,
            typed: false,
            key: "enter".to_owned(),
        }
    }

    fn draw_menu(menu: &MenuState, state: &SelectState, w: u16, h: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| draw(f, Rect::new(0, 0, w, h), menu, state)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows_of(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
            .collect()
    }

    /// Whether the cell stands on the ground of a panel, the tint or the raised ground.
    fn on_panel(buf: &Buffer, x: u16, y: u16) -> bool {
        let bg = Some(buf[(x, y)].bg);
        [Token::Panel, Token::Select, Token::Raised].iter().any(|t| bg == palette::surface(*t))
    }

    /// The rows the panel takes, counted down the middle column.
    fn panel_height(buf: &Buffer) -> usize {
        let mid = buf.area.width / 2;
        (0..buf.area.height).filter(|&y| on_panel(buf, mid, y)).count()
    }

    /// The columns the panel takes in the row of its title.
    fn panel_width(buf: &Buffer) -> usize {
        let rows = rows_of(buf);
        let title = rows.iter().position(|r| r.contains("esc")).unwrap_or(0);
        let y = u16::try_from(title).unwrap_or(0);
        (0..buf.area.width).filter(|&x| on_panel(buf, x, y)).count()
    }

    fn settings_rows(count: usize) -> Vec<MenuRow> {
        (0..count)
            .map(|i| {
                let name = format!("Setting {i}");
                MenuRow {
                    control: Some(toggle(i % 2 == 0)),
                    help: Some("Pick a ready-made workflow to start from".to_owned()),
                    ..plain_row(&format!("s{i}"), &[name.as_str(), "on"])
                }
            })
            .collect()
    }

    fn text_of(line: &RLine<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn the_context_rows_are_not_shown_twice() {
        let part = |label: &str, tokens: u64, permille: u16, tone: StatsTone| BarPart { label: label.to_owned(), tokens, permille, tone };
        let line = |key: &str, section: bool, label: &str, text: &str| StatsViewLine {
            key: key.to_owned(),
            section,
            label: label.to_owned(),
            value: vec![StatsSpan { text: text.to_owned(), tone: StatsTone::Plain }],
        };
        let view = StatsView {
            menu: "context".to_owned(),
            title: "Context and cost".to_owned(),
            bar: vec![part("Messages", 40_000, 200, StatsTone::Plain), part("Free", 160_000, 800, StatsTone::Line)],
            lines: vec![
                line("context", true, "context", ""),
                line("context.Messages", false, "Msgs-row", "40k"),
                line("context.total", false, "total", "40k of 200k tokens"),
                line("spend", true, "spend", ""),
                line("spend.session", false, "this session", "$0.18"),
            ],
            ..StatsView::default()
        };
        let (body, _) = stats_view::body(&view, 60, true);
        let rows: Vec<String> = body.iter().map(text_of).collect();
        assert_eq!(rows[0].trim(), "Context window", "{rows:#?}");
        assert!(rows.iter().all(|r| !r.contains("Msgs-row")), "the parts are in the legend only: {rows:#?}");
        assert!(rows.iter().all(|r| !r.trim_start().starts_with("total")), "the total is the sentence under the bar: {rows:#?}");
        assert!(rows.iter().any(|r| r.trim() == "40k of 200k tokens"), "{rows:#?}");
        assert!(rows.iter().any(|r| r.trim() == "Spend"), "a title with a capital: {rows:#?}");
        assert!(rows.iter().any(|r| r.trim_start().starts_with("This session")), "a label with a capital: {rows:#?}");
    }

    #[test]
    fn a_toggle_has_no_tick() {
        let on = MenuRow { mark: RowMark::On, control: Some(toggle(true)), ..plain_row("a", &["Cache", "on"]) };
        assert!(mark_of(&on).is_none(), "the toggle says on");
        let changed = MenuRow { changed: true, ..on.clone() };
        assert!(matches!(mark_of(&changed), Some(Mark::Changed)), "the dot stays");
        let plain = MenuRow { mark: RowMark::On, ..plain_row("b", &["Provider", "anthropic"]) };
        assert!(matches!(mark_of(&plain), Some(Mark::Chosen)), "a row without a toggle keeps its tick");
    }

    #[test]
    fn the_key_row_names_its_tabs() {
        let cases = [
            ("settings", ["Essentials", "Models"], "group"),
            ("models", ["Lead", "Worker"], "role"),
            ("context", ["Session", "Everything"], "scope"),
            ("screen-help", ["Keys", "Commands"], "next"),
        ];
        for (id, labels, word) in cases {
            let rows = vec![MenuRow { control: Some(toggle(true)), ..plain_row("a", &["Cache", "on"]) }];
            let mut menu = menu_of(id, rows, vec![key_of("enter", "change")]);
            menu.tabs = tabs_of(&labels);
            let list = key_list(&menu, &SelectState::default(), false);
            assert!(list.contains(&(word.to_owned(), "tab".to_owned())), "{id}: {list:?}");
            assert_eq!(list.iter().filter(|(w, _)| w.as_str() == "change").count(), 1, "{id}: one `change`: {list:?}");
        }
    }

    #[test]
    fn panels_take_their_kind() {
        let size = Size::of(120, 36);
        let mut tabbed = menu_of("models", vec![plain_row("a", &["alpha", "one"])], vec![key_of("enter", "choose")]);
        tabbed.tabs = tabs_of(&["Lead", "Worker"]);
        let buf = draw_menu(&tabbed, &SelectState::default(), 120, 36);
        assert_eq!(panel_width(&buf), usize::from(size.panel_grown(Panel::WideList, longest_row(&tabbed))), "{:#?}", rows_of(&buf));
        let mut settings = menu_of("settings", vec![plain_row("a", &["alpha", "one"])], vec![key_of("enter", "choose")]);
        settings.tabs = tabs_of(&["Essentials", "Models"]);
        let buf = draw_menu(&settings, &SelectState::default(), 120, 36);
        assert_eq!(panel_width(&buf), usize::from(size.panel_w(Panel::Settings)), "{:#?}", rows_of(&buf));
        let keys: Vec<MenuRow> = (0..40)
            .map(|i| {
                let name = format!("key {i}");
                plain_row(&format!("k{i}"), &[name.as_str(), "does it"])
            })
            .collect();
        let mut keyed = menu_of("screen-help-keys", keys, vec![]);
        keyed.tabs = tabs_of(&["Keys", "Commands", "Health"]);
        let mut state = SelectState::default();
        let buf = draw_menu(&keyed, &state, 80, 24);
        let tint = palette::surface(Token::Select);
        assert!(buf.content().iter().all(|c| Some(c.bg) != tint), "no row is chosen: {:#?}", rows_of(&buf));
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        on_key(&mut state, &mut keyed, down);
        assert_eq!(state.top, 1, "the arrows scroll the keys");
    }

    #[test]
    fn the_height_is_what_the_tab_needs() {
        let mut menu = menu_of("settings", settings_rows(10), vec![key_of("enter", "change")]);
        menu.tabs = tabs_of(&["Essentials", "Models", "Work"]);
        let buf = draw_menu(&menu, &SelectState::default(), 120, 36);
        assert_eq!(panel_height(&buf), 22, "{:#?}", rows_of(&buf));
        menu.selected = 5;
        let moved = draw_menu(&menu, &SelectState::default(), 120, 36);
        assert_eq!(panel_height(&moved), 22, "moving keeps the height");
        let mut few = menu_of("settings", settings_rows(3), vec![key_of("enter", "change")]);
        few.tabs = tabs_of(&["Essentials", "Models", "Work"]);
        let buf = draw_menu(&few, &SelectState::default(), 120, 36);
        assert_eq!(panel_height(&buf), 22, "at least ten list rows with tabs");
        let long = "A help that goes on and on so that it needs a second row under the list of the panel at this width. ".repeat(2);
        let mut rows = settings_rows(10);
        rows[3].help = Some(long);
        let mut wrapped = menu_of("settings", rows, vec![key_of("enter", "change")]);
        wrapped.tabs = tabs_of(&["Essentials", "Models", "Work"]);
        let buf = draw_menu(&wrapped, &SelectState::default(), 120, 36);
        assert!(panel_height(&buf) > 22, "the longest help gives the rows under the list");
        wrapped.selected = 0;
        assert_eq!(panel_height(&draw_menu(&wrapped, &SelectState::default(), 120, 36)), panel_height(&buf), "the height does not follow the cursor");
    }

    #[test]
    fn the_label_stands_whole() {
        let rows: Vec<MenuRow> = ["Orchestrator", "Implementor", "Worker", "Reviewer", "Utility", "Default"]
            .iter()
            .map(|&name| MenuRow { hint: Some("marks at auto, smallest prefix the provider's own".to_owned()), ..plain_row(name, &[name, "1 hour"]) })
            .collect();
        let menu = menu_of("cache", rows, vec![key_of("c", "customize")]);
        let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 72, 20));
        assert!(screen.iter().any(|r| r.contains("Orchestrator") && r.contains("1 hour")), "the label and its value are whole: {screen:#?}");
        assert!(screen.iter().all(|r| !r.contains("Orche\u{2026}")), "{screen:#?}");
        let budget = vec![
            MenuRow { hint: None, ..plain_row("a", &["Budget of a run", "$5.00", "set in the project file and the user file"]) },
            plain_row("b", &["Budget of a day", "$20.00", "built in"]),
        ];
        let menu = menu_of("budget", budget, vec![key_of("enter", "change")]);
        let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 60, 24));
        assert!(screen.iter().all(|r| !r.contains("$5.00\u{2026}")), "a value that fits is not cut: {screen:#?}");
        assert!(screen.iter().all(|r| !r.contains("   \u{2026}")), "no column of a lone cut sign: {screen:#?}");
    }

    #[test]
    fn long_names_of_one_family_stay_apart() {
        let prefix = "deepseek/deepseek-v4.1-flash-1017-long-context-preview-with-a-name";
        let rows: Vec<MenuRow> = ["alpha", "bravo"]
            .iter()
            .map(|&tail| {
                let name = format!("{prefix}-{tail}");
                plain_row(tail, &[name.as_str(), "128k", "$"])
            })
            .collect();
        let menu = menu_of("models", rows, vec![key_of("enter", "choose")]);
        let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 60, 30));
        // the reading box under the list holds the whole name of the chosen row: only the list shows the cut sign
        let shown: Vec<&String> = screen.iter().filter(|r| r.contains("deepseek/") && r.contains('\u{2026}')).collect();
        assert_eq!(shown.len(), 2, "the names are shortened in the middle: {screen:#?}");
        assert!(shown[0] != shown[1], "the two rows read differently: {screen:#?}");
    }

    #[test]
    fn a_list_grows_to_its_sentences() {
        let rows = vec![
            plain_row("resume", &["/session resume", "Reopen an earlier session"]),
            plain_row("new", &["/session new", "Start a fresh session"]),
        ];
        let menu = menu_of("session", rows, vec![key_of("enter", "run")]);
        let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 300, 20));
        assert!(screen.iter().any(|r| r.contains("Reopen an earlier session")), "{screen:#?}");
        assert!(screen.iter().all(|r| !r.contains('\u{2026}')), "{screen:#?}");
    }

    #[test]
    fn a_sentence_wraps() {
        let footer = "change rules with: teff config permissions.<key> <value> and keep reading until this sentence ends at last";
        let mut menu = menu_of("perm", vec![plain_row("a", &["Mode", "auto"])], vec![key_of("esc", "close")]);
        menu.footer = Some(footer.to_owned());
        let screen = rows_of(&draw_menu(&menu, &SelectState::default(), 60, 24));
        assert!(screen.iter().all(|r| !r.contains('\u{2026}')), "nothing is cut: {screen:#?}");
        let flat: String = screen.concat().split_whitespace().collect();
        let want: String = footer.split_whitespace().collect();
        assert!(flat.contains(&want), "the whole sentence is on the screen: {screen:#?}");
    }

    #[test]
    fn the_help_has_no_file_key() {
        let help = plain_help("Pick a ready-made workflow to start from - workflow.preset", "workflow.preset");
        assert_eq!(help.as_deref(), Some("Pick a ready-made workflow to start from"));
        assert_eq!(plain_help("harness.rtk", "harness.rtk"), None, "a help that is only the key is left out");
        let listed = plain_help("Compact at [0.5|0.7|0.85] - stored 0.6", "context.compact_at");
        assert_eq!(listed.as_deref(), Some("Compact at"));
        let own = plain_help("Compact - context.compact_at - your own value, set in ~/.teff/config.toml", "context.compact_at");
        assert_eq!(own.as_deref(), Some("Compact - your own value, set in ~/.teff/config.toml"));
    }

    #[test]
    fn what_is_behind_a_menu_keeps_its_colours_dimmer() {
        let ink = theme::color_at(Token::Path, theme::depth(), true).expect("a colour at truecolor");
        let ground = palette::surface(Token::Panel).expect("a ground at truecolor");
        let mut terminal = Terminal::new(TestBackend::new(6, 3)).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                f.buffer_mut().set_style(Rect::new(1, 1, 1, 1), RStyle::default().fg(ink).bg(ground).add_modifier(Modifier::BOLD));
                overlay::dim_behind(f, area);
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        let cell = &buf[(1, 1)];
        assert_eq!(theme::sgr_color(cell.fg, true), "38;2;12;81;91", "the text times 0.38");
        assert_eq!(theme::sgr_color(cell.bg, false), "48;2;9;10;11", "the ground times 0.6");
        assert!(!cell.modifier.contains(Modifier::BOLD), "bold is off");
        assert_eq!(theme::sgr_color(buf[(3, 2)].fg, true), "38;2;90;90;90", "a cell without a text colour counts as the text");
    }
}
