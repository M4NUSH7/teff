//! The search box of a menu: printable keys build a query, every change goes to the command as
//! a `search` action, and the keys that steer the list (Tab, Left, Right, Ctrl+G) go as their
//! names. A menu without a `search` is not touched.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{MenuTab, Op};

use super::menu::{MenuState, Reaction};
use super::palette;
use crate::transcript::Style;

/// Shown after the cursor while the query is empty (the menu event's hint is the same text).
pub const HINT: &str = "type to search";
/// Letters pressed with alt: a terminal cannot tell their ctrl form from another key, or the search uses it.
const ALT_LETTERS: [char; 6] = ['c', 'h', 'i', 'j', 'm', 'u'];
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

/// The listed key a chord stands for: ctrl+d is `d`, alt+c is `c`, alt+s is `S`, a listed `ctrl+g` is itself.
pub fn chord(key: KeyEvent, listed: impl Fn(&str) -> bool) -> Option<String> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    if ctrl == alt {
        return None;
    }
    if ctrl {
        let own = format!("ctrl+{c}");
        if listed(&own) {
            return Some(own);
        }
        let name = c.to_string();
        return (c.is_ascii_lowercase() && !ALT_LETTERS.contains(&c) && listed(&name)).then_some(name);
    }
    if c.is_ascii_uppercase() {
        let name = c.to_string();
        return listed(&name).then_some(name);
    }
    let lower = c.to_string();
    if ALT_LETTERS.contains(&c) && listed(&lower) {
        return Some(lower);
    }
    let upper = c.to_ascii_uppercase().to_string();
    (c.is_ascii_lowercase() && listed(&upper)).then_some(upper)
}

/// How a user presses the listed key `name`: `d` is ctrl+d, `c` is alt+c, `S` is alt+s, other names stand as they are.
pub fn chord_label(name: &str) -> String {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_uppercase() => format!("alt+{}", c.to_ascii_lowercase()),
        (Some(c), None) if ALT_LETTERS.contains(&c) => format!("alt+{c}"),
        (Some(c), None) if c.is_ascii_lowercase() => format!("ctrl+{c}"),
        _ => name.to_owned(),
    }
}

/// Whether the menu lists the key `name`; `left/right` lists both arrows.
pub fn lists(menu: &MenuState, name: &str) -> bool {
    menu.keys
        .iter()
        .any(|k| k.key == name || (k.key == "left/right" && (name == "left" || name == "right")))
}

/// A key of a menu with an engine search: text goes as `search`; Tab, Left and Right only when the menu lists them.
pub fn on_overlay_key(menu: &mut MenuState, key: KeyEvent) -> Option<Reaction> {
    let query = menu.search.clone()?;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    Some(match key.code {
        KeyCode::Char('u') if ctrl && !alt => {
            if query.is_empty() {
                return Some(Reaction::default());
            }
            search(menu, String::new())
        }
        KeyCode::Char(c) if ctrl == alt && !c.is_control() => {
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
        KeyCode::Esc if !query.is_empty() => search(menu, String::new()),
        KeyCode::Tab | KeyCode::Left | KeyCode::Right => {
            let name = match key.code {
                KeyCode::Tab => "tab",
                KeyCode::Left => "left",
                _ => "right",
            };
            if lists(menu, name) {
                send(menu, name, None)
            } else {
                Reaction::default()
            }
        }
        _ => return None,
    })
}

/// The command that opens the tab after (or before) `at`, wrapping at the ends; `run` is `name args`.
pub fn tab_command(tabs: &[MenuTab], at: usize, back: bool) -> Option<Op> {
    let n = tabs.len();
    if n == 0 {
        return None;
    }
    let at = at.min(n - 1);
    let next = if back { (at + n - 1) % n } else { (at + 1) % n };
    let run = tabs[next].run.trim();
    let (name, args) = run.split_once(char::is_whitespace).unwrap_or((run, ""));
    Some(Op::SlashCommand { name: name.to_owned(), args: args.trim().to_owned() })
}
