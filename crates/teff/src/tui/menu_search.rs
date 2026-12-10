//! The search box of a menu: printable keys build a query, every change goes to the command as
//! a `search` action, and the keys that steer the list (Tab, Left, Right, Ctrl+G) go as their
//! names. A menu without a `search` is not touched.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::Op;

use super::menu::{MenuState, Reaction};
use super::palette;
use crate::transcript::Style;

/// Shown after the cursor while the query is empty (the menu event's hint is the same text).
const HINT: &str = "type to search";
/// Rows a Page key moves.
const PAGE: usize = 10;

fn send(menu: &MenuState, key: &str, input: Option<String>) -> Reaction {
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

/// Sets the query and sends it; the list starts again at its first row.
fn search(menu: &mut MenuState, query: String) -> Reaction {
    menu.search = Some(query.clone());
    menu.pending.push(query.clone());
    menu.selected = 0;
    send(menu, "search", Some(query))
}

// [SOT:menu:search] a key the search box takes; `None` leaves it to the menu's own keys.
pub fn on_key(menu: &mut MenuState, key: KeyEvent) -> Option<Reaction> {
    let query = menu.search.clone()?;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let last = menu.rows.len().saturating_sub(1);
    Some(match key.code {
        KeyCode::Char('u') if ctrl => {
            if query.is_empty() {
                return Some(Reaction::default());
            }
            search(menu, String::new())
        }
        KeyCode::Char('g') if ctrl => send(menu, "ctrl+g", None),
        KeyCode::Char(c) if !ctrl => {
            let mut query = query;
            query.push(c);
            search(menu, query)
        }
        KeyCode::Backspace => {
            let mut query = query;
            if query.pop().is_none() {
                return Some(Reaction::default());
            }
            search(menu, query)
        }
        KeyCode::Tab => send(menu, "tab", None),
        KeyCode::Left => send(menu, "left", None),
        KeyCode::Right => send(menu, "right", None),
        KeyCode::Up => {
            menu.selected = menu.selected.saturating_sub(1);
            Reaction::default()
        }
        KeyCode::Down => {
            menu.selected = (menu.selected + 1).min(last);
            Reaction::default()
        }
        KeyCode::PageUp => {
            menu.selected = menu.selected.saturating_sub(PAGE);
            Reaction::default()
        }
        KeyCode::PageDown => {
            menu.selected = (menu.selected + PAGE).min(last);
            Reaction::default()
        }
        KeyCode::Home => {
            menu.selected = 0;
            Reaction::default()
        }
        KeyCode::End => {
            menu.selected = last;
            Reaction::default()
        }
        // clears the query and keeps the menu; an empty query falls through to close it
        KeyCode::Esc if !query.is_empty() => search(menu, String::new()),
        _ => return None,
    })
}

/// The search line drawn under the title: `search: <query>` and the block cursor, with the
/// hint after the cursor while the query is empty.
pub fn line(menu: &MenuState) -> Option<RLine<'static>> {
    let query = menu.search.as_ref()?;
    let mut spans = vec![
        RSpan::styled("search: ", palette::style(Style::Dim)),
        RSpan::styled(query.clone(), palette::style(Style::Plain)),
        RSpan::styled("\u{2588}", palette::style(Style::Plain)),
    ];
    if query.is_empty() {
        spans.push(RSpan::styled(HINT, palette::style(Style::Dim)));
    }
    Some(RLine::from(spans))
}
