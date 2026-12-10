//! The empty branch of a menu: status, action and CLI line in place of the table, footer and
//! key legend.

use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::MenuEmpty;

use super::menu::MenuState;
use super::palette;
use crate::transcript::Style;

/// The empty state that is showing: the menu has one and no rows.
fn active(menu: &MenuState) -> Option<&MenuEmpty> {
    menu.rows.is_empty().then_some(menu.empty.as_ref()).flatten()
}

/// `text` cut into lines of at most `width` columns at spaces; a word longer than that stays whole.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match out.last_mut() {
            Some(line) if RSpan::raw(&*line).width() + 1 + RSpan::raw(word).width() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_string()),
        }
    }
    out
}

// [SOT:menu:empty] Under the title: the status (plain), `[key] action` (bold), `or run: cli` (dim).
pub fn lines(menu: &MenuState, width: usize) -> Option<Vec<RLine<'static>>> {
    let empty = active(menu)?;
    let width = width.saturating_sub(1).max(1);
    let mut out = vec![RLine::from(RSpan::styled(menu.title.clone(), palette::style(Style::Bold)))];
    let mut push = |text: &str, style: Style| {
        for line in wrap(text, width) {
            out.push(RLine::from(RSpan::styled(line, palette::style(style))));
        }
    };
    push(&empty.status, Style::Plain);
    if let (Some(key), Some(action)) = (&empty.key, &empty.action) {
        push(&format!("[{key}] {action}"), Style::Bold);
    }
    if let Some(cli) = &empty.cli {
        push(&format!("or run: {cli}"), Style::Dim);
    }
    Some(out)
}

/// Whether the key `key` may act: with an empty state showing, only its action key and `esc`.
pub fn allows(menu: &MenuState, key: &str) -> bool {
    match active(menu) {
        None => true,
        Some(empty) => key == "esc" || empty.key.as_deref() == Some(key),
    }
}
