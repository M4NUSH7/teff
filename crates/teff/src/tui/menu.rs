//! The generic menu: a table in the live area, driven by `Event::Menu`, answered with
//! `Op::MenuAction`. No colour (plan 17): the selected row is `Reverse`, headers are `Dim`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
#[cfg(test)]
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{Event, MenuEmpty, MenuKey, MenuRow, MenuTab, Op};

use super::menu_editor::{self, Editor, Outcome};
#[cfg(test)]
use super::palette;
use super::{menu_empty, menu_search};
#[cfg(test)]
use crate::transcript::Style;

/// Rows the menu may take on a comfortable terminal: title, headers, the visible rows, footer, key legend.
#[cfg(test)]
pub const MAX_MENU: u16 = 14;
/// Lines the menu takes besides its rows: title, column header, footer, key legend.
#[cfg(test)]
const CHROME: usize = 4;
/// Data rows a menu keeps however short the terminal is.
#[cfg(test)]
const MIN_ROWS: usize = 3;

#[derive(Clone, Debug)]
pub struct MenuState {
    pub id: String,
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<MenuRow>,
    pub keys: Vec<MenuKey>,
    pub footer: Option<String>,
    pub selected: usize,
    pub editor: Option<Editor>,
    /// The search query of the menu's search box; `None` when it has none.
    pub search: Option<String>,
    /// The words of the menu's search box when it is empty (`search.hint`); empty when it has none.
    pub search_hint: String,
    /// The queries sent as `search` actions that the command has not echoed yet, oldest first.
    pub pending: Vec<String>,
    pub empty: Option<MenuEmpty>,
    /// The tabs of the menu and the open one; empty for a menu without tabs.
    pub tabs: Vec<MenuTab>,
    pub tab: usize,
}

/// What a key did to the menu.
#[derive(Debug, Default, PartialEq)]
pub struct Reaction {
    pub op: Option<Op>,
    /// The menu is over (`esc`); the engine's `MenuClosed` that follows is then a no-op.
    pub close: bool,
}

impl MenuState {
    // [SOT:tui:name-box] a menu that asks for a name has no search row
    pub fn asks_for_a_name(&self) -> bool {
        self.id == "rename"
    }

    /// Builds the state from an `Event::Menu`; other events give `None`.
    pub fn from_event(ev: &Event) -> Option<MenuState> {
        let Event::Menu {
            menu,
            title,
            columns,
            rows,
            keys,
            footer,
            selected,
            search,
            empty,
            tabs,
            tab,
        } = ev
        else {
            return None;
        };
        let selected = selected
            .as_ref()
            .and_then(|key| rows.iter().position(|r| &r.key == key))
            .unwrap_or(0);
        let mut state = MenuState {
            id: menu.clone(),
            title: title.clone(),
            columns: columns.clone(),
            rows: rows.clone(),
            keys: keys.clone(),
            footer: footer.clone(),
            selected,
            editor: None,
            search: search.as_ref().map(|s| s.query.clone()),
            search_hint: search.as_ref().map(|s| s.hint.clone()).unwrap_or_default(),
            pending: Vec::new(),
            empty: empty.clone(),
            tabs: tabs.clone(),
            tab: *tab,
        };
        if state.asks_for_a_name()
            && let Some(prompt) = state.selected_row().and_then(|r| r.prompt.clone())
        {
            let editor = menu_editor::open(&state, "enter", &prompt);
            state.editor = Some(editor);
        }
        Some(state)
    }

    /// A newer menu with the same id redraws in place: the row under the cursor stays under
    /// it when the new menu still has that row and does not name one itself. While search
    /// actions are unanswered, only the answer to the last of them redraws (see `pending`).
    pub fn replace_with(&mut self, mut newer: MenuState, named_selection: bool) {
        // an echo of an earlier query never rolls the typed text back or redraws the rows: only
        // the echo of the newest query is taken
        if !self.pending.is_empty() {
            let at = newer.search.as_ref().and_then(|s| self.pending.iter().position(|q| q == s));
            match at {
                Some(i) => {
                    self.pending.drain(..=i);
                    if !self.pending.is_empty() {
                        return;
                    }
                }
                None => return,
            }
        }
        if !named_selection
            && let Some(old) = self.rows.get(self.selected)
            && let Some(at) = newer.rows.iter().position(|r| r.key == old.key)
        {
            newer.selected = at;
        }
        *self = newer;
    }

    pub fn selected_row(&self) -> Option<&MenuRow> {
        self.rows.get(self.selected)
    }

    fn action(&self, key: &str, input: Option<String>) -> Op {
        Op::MenuAction {
            menu: self.id.clone(),
            row: self.selected_row().map(|r| r.key.clone()),
            key: key.to_owned(),
            input,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Reaction {
        if key.kind == KeyEventKind::Release {
            return Reaction::default();
        }
        if self.editor.is_some() {
            return self.on_editor_key(key);
        }
        if let Some(reaction) = menu_search::on_key(self, key) {
            return reaction;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Reaction::default()
            }
            KeyCode::Down => {
                if self.selected + 1 < self.rows.len() {
                    self.selected += 1;
                }
                Reaction::default()
            }
            KeyCode::Esc => Reaction {
                op: Some(self.action("esc", None)),
                close: true,
            },
            code if !ctrl => {
                let name = match code {
                    KeyCode::Enter => "enter".to_owned(),
                    KeyCode::Char(' ') => "space".to_owned(),
                    KeyCode::Char(c) => c.to_string(),
                    _ => return Reaction::default(),
                };
                self.press(&name)
            }
            _ => Reaction::default(),
        }
    }

    /// A listed key: open its prompt, or send it. Enter on a row with a prompt opens it.
    fn press(&mut self, name: &str) -> Reaction {
        if !menu_empty::allows(self, name) {
            return Reaction::default();
        }
        if name == "enter"
            && let Some(prompt) = self.selected_row().and_then(|r| r.prompt.clone())
        {
            self.editor = Some(menu_editor::open(self, name, &prompt));
            return Reaction::default();
        }
        let Some(listed) = self.keys.iter().find(|k| k.key == name).cloned() else {
            return Reaction::default();
        };
        match listed.prompt {
            Some(p) => {
                self.editor = Some(menu_editor::open(self, &listed.key, &p));
                Reaction::default()
            }
            None => Reaction {
                op: Some(self.action(name, None)),
                close: false,
            },
        }
    }

    fn on_editor_key(&mut self, key: KeyEvent) -> Reaction {
        let Some(editor) = self.editor.as_mut() else {
            return Reaction::default();
        };
        let name = editor.key.clone();
        match menu_editor::on_key(editor, key) {
            Outcome::Continue => Reaction::default(),
            Outcome::Cancel => {
                self.editor = None;
                Reaction::default()
            }
            Outcome::Submit(text) => {
                self.editor = None;
                Reaction {
                    op: Some(self.action(&name, Some(text))),
                    close: false,
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(editor) = self.editor.as_mut() {
            menu_editor::paste(editor, text);
        }
    }

    /// The key legend: `[e] edit  [esc] close`.
    #[cfg(test)]
    pub fn legend(&self) -> String {
        self.keys
            .iter()
            .map(|k| format!("[{}] {}", k.key, k.label))
            .collect::<Vec<_>>()
            .join("  ")
    }

    // [SOT:layout:density] a compact terminal gives the menu fewer rows: the title, column header, footer and legend stay
    /// The table in the `rows` lines the view has (at most `MAX_MENU`): the title, the column
    /// header, the footer and the key legend always, as many data rows as fit (at least 3) scrolled
    /// to keep the selected row visible, and `N more` after the footer when rows are cut.
    #[cfg(test)]
    pub fn lines(&self, width: usize, rows: usize) -> Vec<RLine<'static>> {
        if let Some(editor) = &self.editor {
            let rows = menu_editor::lines(editor, width);
            if !rows.is_empty() {
                return rows;
            }
        }
        if let Some(rows) = menu_empty::lines(self, width) {
            return rows;
        }
        let search = menu_search::line(self);
        let fixed = CHROME + usize::from(search.is_some());
        let visible = rows.min(usize::from(MAX_MENU)).saturating_sub(fixed).max(MIN_ROWS);
        let top = if self.selected < visible {
            0
        } else {
            self.selected + 1 - visible
        };
        let end = (top + visible).min(self.rows.len());
        let shown = &self.rows[top.min(end)..end];
        let cut = self.rows.len() - shown.len();

        let widths = column_widths(&self.columns, shown, width);
        let row_text = |cells: &[String]| -> String {
            let mut out = String::from(" ");
            for (i, w) in widths.iter().enumerate() {
                let cell = cells.get(i).map(String::as_str).unwrap_or("");
                out.push_str(&fit(cell, *w));
                if i + 1 < widths.len() {
                    out.push_str("  ");
                }
            }
            out.trim_end().to_owned()
        };

        let mut lines = vec![RLine::from(RSpan::styled(
            self.title.clone(),
            palette::style(Style::Bold),
        ))];
        lines.extend(search);
        lines.push(RLine::from(RSpan::styled(
            row_text(&self.columns),
            palette::style(Style::Dim),
        )));
        for (i, r) in shown.iter().enumerate() {
            let style = if top + i == self.selected {
                Style::Reverse
            } else if r.dim {
                Style::Dim
            } else {
                Style::Plain
            };
            lines.push(RLine::from(RSpan::styled(row_text(&r.cells), palette::style(style))));
        }
        let footer = self.footer.clone().unwrap_or_default();
        let footer = match (cut, footer.is_empty()) {
            (0, _) => footer,
            (n, true) => format!("{n} more"),
            (n, false) => format!("{footer} \u{b7} {n} more"),
        };
        lines.push(RLine::from(RSpan::styled(footer, palette::style(Style::Dim))));
        lines.push(RLine::from(RSpan::styled(
            self.legend(),
            palette::style(Style::Bold),
        )));
        lines
    }
}

/// The narrowest a column shrinks to before the first column gives way instead.
#[cfg(test)]
const MIN_COLUMN: usize = 4;

#[cfg(test)]
fn cell_width(text: &str) -> usize {
    RSpan::raw(text).width()
}

/// Column widths for `width` terminal columns, measured over the rows on screen. The first
/// column keeps its natural width; when the table is too wide the widest of the others give
/// way first, so the last column stays visible however long a middle cell is.
#[cfg(test)]
fn column_widths(headers: &[String], shown: &[MenuRow], width: usize) -> Vec<usize> {
    let columns = headers
        .len()
        .max(shown.iter().map(|r| r.cells.len()).max().unwrap_or(0));
    let mut natural = vec![0usize; columns];
    let rows = shown.iter().map(|r| r.cells.as_slice());
    for cells in std::iter::once(headers).chain(rows) {
        for (i, c) in cells.iter().enumerate() {
            natural[i] = natural[i].max(cell_width(c));
        }
    }
    if columns < 2 {
        // one column: the whole line
        return natural.iter().map(|w| (*w).min(width.saturating_sub(1))).collect();
    }
    // one leading space, two between columns
    let room = width.saturating_sub(1 + 2 * (columns - 1));
    if natural.iter().sum::<usize>() <= room {
        return natural;
    }
    let first = natural[0].min(room.saturating_sub(MIN_COLUMN * (columns - 1)).max(MIN_COLUMN));
    let budget = room.saturating_sub(first);
    let mut rest = natural.split_off(1);
    while rest.iter().sum::<usize>() > budget {
        let widest = (0..rest.len()).max_by_key(|i| rest[*i]).unwrap_or(0);
        if rest[widest] <= MIN_COLUMN {
            break;
        }
        rest[widest] -= 1;
    }
    std::iter::once(first).chain(rest).collect()
}

/// `text` padded to `width` columns, or cut to fit with a closing `…`.
#[cfg(test)]
fn fit(text: &str, width: usize) -> String {
    if cell_width(text) <= width {
        let mut out = text.to_owned();
        out.push_str(&" ".repeat(width - cell_width(text)));
        return out;
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = cell_width(c.encode_utf8(&mut [0; 4]));
        if used + w > width - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out.push_str(&" ".repeat(width - used - 1));
    out
}
