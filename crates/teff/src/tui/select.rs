//! The menu overlay: one surface, a search row, tabs, groups, marks and one set of keys for every menu.

#![allow(dead_code, reason = "the full screen draws the menus through it")]

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line as RLine, Span as RSpan};
use ratatui::widgets::Paragraph;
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

/// The fewest list rows a menu with tabs keeps, so that its height stays the same on every tab.
const MAX_LIST: usize = 14;
/// Rows of the help of a row.
const HELP_ROWS: usize = 1;
/// Rows of the help of the settings screen, when the screen has room.
const SETTINGS_HELP_ROWS: usize = 2;
/// Rows the editor takes under the list: the label and the value.
const EDIT_ROWS: usize = 2;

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
        if engine {
            if let Some(done) = menu_search::on_overlay_key(menu, key) {
                return done;
            }
        } else if !state.query.is_empty() {
            clear_query(state, menu);
            return Reaction::default();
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
            navigate(state, menu, key.code);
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

/// A row of a text menu whose second column wraps.
fn wraps(menu: &MenuState, row: &MenuRow) -> bool {
    is_text_menu(menu) && row.control.is_none() && row.cells.len() > 1 && row.hint.is_none()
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
    match row.mark {
        RowMark::On => Some(Mark::Chosen),
        RowMark::Warn => Some(Mark::Refused),
        RowMark::Fail => Some(Mark::Failed),
        _ => None,
    }
}

/// The whole text of a row, as the reading box and the reader show it.
fn whole_text(row: &MenuRow, query_active: bool) -> String {
    let mut all = row.cells.clone();
    all.extend(row.hint.clone().or_else(|| row.group.clone().filter(|_| query_active)).filter(|h| !h.is_empty()));
    all.join(" ".repeat(usize::from(space::CELL)).as_str())
}

/// The columns the rows of a list share.
struct Cols {
    /// The width of the first cell of a row with more cells.
    first: usize,
    /// The widths of the cells between the first cell and the value.
    mids: Vec<usize>,
    /// The longest label of a row that has a value or a control.
    longest: usize,
}

fn columns(menu: &MenuState, shown: &[usize], query_active: bool, tw: usize) -> Cols {
    let mut first = 0;
    let mut mids: Vec<usize> = Vec::new();
    for &i in shown {
        let row = &menu.rows[i];
        if wraps(menu, row) {
            first = first.max(row.cells.first().map_or(0, |c| width_of(c)));
            continue;
        }
        let (label, _) = split_row(row, query_active);
        first = first.max(label.first().map_or(0, |c| width_of(c)));
        for (k, cell) in label.iter().skip(1).enumerate() {
            if mids.len() <= k {
                mids.push(0);
            }
            mids[k] = mids[k].max(width_of(cell));
        }
    }
    let first = parts::first_col(first, tw);
    let mut longest = 0;
    for &i in shown {
        let row = &menu.rows[i];
        if wraps(menu, row) {
            continue;
        }
        let (label, right) = split_row(row, query_active);
        if row.control.is_none() && !matches!(right, Right::Column(_)) {
            continue;
        }
        let width = if label.len() > 1 {
            first + (1..label.len()).map(|k| usize::from(space::CELL) + mids.get(k - 1).copied().unwrap_or(0)).sum::<usize>()
        } else {
            label.first().map_or(0, |c| width_of(c))
        };
        longest = longest.max(width);
    }
    Cols { first, mids, longest }
}

/// The first cell of a row: plain, or dim for a row that only reads.
fn name_cell(row: &MenuRow, text: &str, chosen: bool) -> PCell {
    if row.dim && !chosen { PCell::dim(text) } else { PCell::plain(text) }
}

/// The cells of the label of a row, in the columns of the list.
fn label_cells(row: &MenuRow, label: &[String], cols: &Cols, chosen: bool) -> Vec<PCell> {
    let many = label.len() > 1;
    label
        .iter()
        .enumerate()
        .map(|(k, text)| {
            let cell = if k == 0 { name_cell(row, text, chosen) } else { PCell::dim(text.as_str()) };
            match (many, k) {
                (false, _) => cell,
                (true, 0) => cell.padded(cols.first),
                (true, _) => cell.padded(cols.mids.get(k - 1).copied().unwrap_or(0)),
            }
        })
        .collect()
}

/// The lines of a row of a text menu: the first cell, then the second column wrapped.
fn text_lines(row: &MenuRow, cols: &Cols, grid: Grid, chosen: bool, mark: Option<Mark>) -> Vec<RLine<'static>> {
    let first = row.cells.first().map_or("", String::as_str);
    let rest = row.cells.get(1..).unwrap_or(&[]).join(" ");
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
                } else {
                    let (label, right) = split_row(row, query_active);
                    let cells = label_cells(row, &label, cols, chosen);
                    let control = row.control.as_ref().map(|c| (c, stop_at(state, row)));
                    let shown = parts::list_row(&cells, control, right.value(), mark, chosen, grid);
                    out.lines.push(shown.line);
                    shown.shortened
                };
                out.starts.push(start);
                out.cut |= cut;
                if chosen {
                    out.chosen = Some((start, out.lines.len()));
                    out.cut_chosen = cut;
                    out.text = Some(whole_text(row, query_active));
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
    } else if menu.selected >= menu.rows.len() {
        let at = menu.selected - menu.rows.len();
        if let Some(add) = adds(menu).get(at) {
            list.push((add.label.clone(), "enter".to_owned()));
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
        for k in &menu.keys {
            let skip = matches!(k.key.as_str(), "esc" | "left" | "right" | "left/right")
                || (k.key == "tab" && !menu.tabs.is_empty())
                || !menu_empty::allows(menu, &k.key)
                || (row.is_none() && k.prompt.as_ref().is_some_and(needs_row));
            if !skip {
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
    let Some(row) = menu.selected_row() else {
        return menu.footer.clone().filter(|f| !f.is_empty());
    };
    let help = row.help.clone().filter(|h| !h.is_empty());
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
    help.or_else(|| menu.footer.clone().filter(|f| !f.is_empty()))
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
                Right::Column(value) => joined + gap + width_of(&value).min(usize::from(space::VALUE)),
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

// [SOT:tui:select] draws the menu as one panel in `area`: title, tabs, search, groups and rows, reading box or help, keys
pub fn draw(frame: &mut Frame, area: Rect, menu: &MenuState, state: &SelectState) {
    if area.width < 24 || area.height < 8 {
        return;
    }
    let size = Size::of(area.width, area.height);
    let gap = usize::from(size.menu_gap());
    let question = is_question(menu);
    let has_tabs = !menu.tabs.is_empty();
    let has_controls = menu.rows.iter().any(|r| r.control.is_some());
    let kind = if has_tabs || has_controls { Panel::Settings } else { Panel::Small };
    let panel_w = if has_tabs || has_controls { size.panel_w(kind) } else { size.panel_grown(kind, longest_row(menu)) };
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
    let list_want = (if has_tabs { want.max(MAX_LIST) } else { want }).max(1);
    let help_rows = if menu.id.contains("settings") && !size.tiny() { SETTINGS_HELP_ROWS } else { HELP_ROWS };
    let read_rows = if plan.cut { usize::from(size.read_box()) } else { 0 };
    let edit_rows = if editable(menu) { EDIT_ROWS } else { 0 };
    let note = note_lines(state, tw);
    let foot_rows = help_rows.max(read_rows).max(edit_rows).max(note.len());
    let foot_gap = if foot_rows > 0 { gap } else { 0 };
    let tabs_rows = if has_tabs { 1 + gap } else { 0 };
    let search_rows = if question { 0 } else { 1 + gap };
    let fixed = |after: usize| head(size) + tabs_rows + search_rows + after + foot_rows + foot_gap + 1 + foot_pad(size);
    let cap = usize::from(size.panel_h(u16::MAX));
    let after = if fixed(gap) + list_want > cap { gap.max(1) } else { gap };
    let panel = overlay::panel(frame, area, &menu.title, panel_w, u16::try_from(fixed(after) + list_want).unwrap_or(u16::MAX));
    let h = usize::from(panel.height);
    let list_h = h.saturating_sub(fixed(after)).max(1);

    let mut y = head(size);
    if has_tabs {
        let open = query_of(state, menu).is_empty().then_some(menu.tab);
        put_row(frame, panel, y, indent(overlay::tabs(&menu.tabs, open, u16::try_from(tw).unwrap_or(u16::MAX))));
        y += tabs_rows;
    }
    if !question {
        let hint = if menu.search_hint.is_empty() { menu_search::HINT } else { menu.search_hint.as_str() };
        let field = overlay::field(query_of(state, menu), hint, u16::try_from(tw).unwrap_or(u16::MAX));
        put_row(frame, panel, y, indent(field));
        y += search_rows;
    }

    // the list
    if let Some(lines) = empty {
        for (n, line) in lines.into_iter().skip(1).take(list_h).enumerate() {
            put_row(frame, panel, y + n, indent(line));
        }
    } else {
        let top = window_top(main.chosen, list_h);
        for (n, line) in main.lines.iter().skip(top).take(list_h).enumerate() {
            put_row(frame, panel, y + n, line.clone());
        }
        let below = main.starts.iter().filter(|&&start| start >= top + list_h).count();
        if below > 0 {
            put_row(frame, panel, y + list_h, indent(parts::more(below)));
        }
        state.page.set(main.starts.iter().filter(|&&start| start >= top && start < top + list_h).count());
    }

    // the rows under the list, then the keys
    let keys_at = h.saturating_sub(foot_pad(size) + 1);
    let foot_at = keys_at.saturating_sub(foot_gap + foot_rows);
    for (n, line) in foot_lines(menu, state, main, &note, size, width, foot_rows).into_iter().take(foot_rows).enumerate() {
        put_row(frame, panel, foot_at + n, line);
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
    let text = menu.selected_row().map(|row| whole_text(row, query_active)).unwrap_or_default();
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

/// Draws the stats screen as an overlay in `area`.
pub fn draw_stats(frame: &mut Frame, area: Rect, view: &StatsView) {
    if area.width < 24 || area.height < 8 {
        return;
    }
    let size = Size::of(area.width, area.height);
    let gap = usize::from(size.menu_gap());
    let has_tabs = !view.tabs.is_empty();
    let period = view.period.as_ref();
    let fixed = (if has_tabs { 1 + gap } else { 0 }) + gap + usize::from(period.is_some()) + 2;
    let cap = usize::from(area.height.saturating_sub(6)).saturating_sub(fixed).max(1);
    let panel = size.panel_w(Panel::Settings);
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
    let footer = RLine::from(RSpan::styled(clip(&view.footer, width), dim()));
    put(frame, inner, y, 0, footer);
    let mut list: Vec<(String, String)> = Vec::new();
    if period.is_some() {
        list.push(("period".to_owned(), "\u{2190}/\u{2192}".to_owned()));
    }
    for k in view.keys.iter().filter(|k| k.key != "esc") {
        list.push((k.label.clone(), menu_search::chord_label(&k.key)));
    }
    put(frame, inner, y + 1, 0, parts::keys_row(&pairs(&list), width));
}
