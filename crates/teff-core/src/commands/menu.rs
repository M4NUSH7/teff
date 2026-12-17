//! Output helpers for commands: a text block, and the generic menu protocol.

use crate::engine::CommandCx;
use crate::protocol::{Event, Menu, MenuKey, MenuPrompt, MenuRow, TextKind};

use super::primaries;
use super::registry::Registry;

fn finding(text: &str) -> Event {
    Event::Text {
        kind: TextKind::Finding,
        text: text.to_string(),
        done: true,
    }
}

/// A `Text { kind: Finding, done: true }` block. Does not wait: a full channel drops it, so
/// output of more than a line goes through [`say_lines`].
pub fn say(cx: &CommandCx<'_>, text: &str) {
    let _ = cx.events().try_send(finding(text));
}

/// One block per line, waiting for room in the channel.
pub async fn say_lines(cx: &mut CommandCx<'_>, lines: &[String]) {
    for line in lines {
        if cx.events().send(finding(line)).await.is_err() {
            return;
        }
    }
}

fn section_event(title: &str) -> Event {
    Event::Text {
        kind: TextKind::Section,
        text: title.to_string(),
        done: true,
    }
}

/// A section title (`TextKind::Section`) between groups of output; the front end draws it as
/// a rule. Does not wait, like [`say`]; grouped output goes through [`say_sections`].
pub fn section(cx: &CommandCx<'_>, title: &str) {
    let _ = cx.events().try_send(section_event(title));
}

/// A section title as one line of plain text, for printers without a transcript
/// (`teff stats`): `── title ─────` filled to `width` columns.
pub fn section_rule(title: &str, width: usize) -> String {
    let head = format!("── {title} ");
    let fill = width.saturating_sub(head.chars().count());
    format!("{head}{}", "─".repeat(fill))
}

/// Groups of lines, each under its section title, waiting for room in the channel. A group
/// with no lines is left out.
pub async fn say_sections(cx: &mut CommandCx<'_>, groups: &[(String, Vec<String>)]) {
    for (title, lines) in groups {
        if lines.is_empty() {
            continue;
        }
        if cx.events().send(section_event(title)).await.is_err() {
            return;
        }
        say_lines(cx, lines).await;
    }
}

/// A line the user has to notice: an `Error` event.
pub fn complain(cx: &CommandCx<'_>, message: &str) {
    let _ = cx.events().try_send(Event::Error {
        message: message.to_string(),
    });
}

/// Emits `Event::Menu` and remembers `owner` (a command name) as the handler of its keys.
pub fn open_menu(cx: &CommandCx<'_>, owner: &str, mut m: Menu) {
    if let Some(registry) = cx.get::<Registry>() {
        registry.set_owner(&m.menu, owner);
    }
    if m.tabs.is_empty() {
        m.tabs = primaries::tabs(&m.menu);
        m.tab = primaries::tab_at(&m.menu);
    }
    let _ = cx.events().try_send(m.into());
}

/// Closes a menu from the command side (a chosen row ends it).
pub fn close_menu(cx: &CommandCx<'_>, menu: &str) {
    if let Some(registry) = cx.get::<Registry>() {
        registry.forget_owner(menu);
    }
    let _ = cx.events().try_send(Event::MenuClosed {
        menu: menu.to_string(),
    });
}

pub fn menu_row(key: &str, cells: Vec<String>) -> MenuRow {
    MenuRow {
        key: key.to_string(),
        cells,
        dim: false,
        ..MenuRow::default()
    }
}

pub fn menu_key(key: &str, label: &str) -> MenuKey {
    MenuKey {
        key: key.to_string(),
        label: label.to_string(),
        prompt: None,
    }
}

pub fn menu_key_prompt(key: &str, label: &str, prompt: MenuPrompt) -> MenuKey {
    MenuKey {
        key: key.to_string(),
        label: label.to_string(),
        prompt: Some(prompt),
    }
}

/// Whether the session re-reads `key` on a reload (controls, roles, effort, providers, cache, judge).
pub fn is_live(key: &str) -> bool {
    const LIVE: [&str; 7] = [
        "harness",
        "workflow.roles",
        "workflow.effort",
        "workflow.agents",
        "providers",
        "cache",
        "judge",
    ];
    LIVE.iter().any(|p| key == *p || key.strip_prefix(p).is_some_and(|rest| rest.starts_with('.')))
}

/// After a write: reloads, prints each warning, then `applies now` and/or `applies next session` by [`is_live`].
pub fn applied(cx: &mut CommandCx<'_>) {
    match cx.reload_changed() {
        Ok((warnings, changed)) => {
            for w in &warnings {
                complain(cx, w);
            }
            let later = changed.iter().any(|k| !is_live(k));
            if !later || changed.iter().any(|k| is_live(k)) {
                say(cx, "applies now");
            }
            if later {
                say(cx, "applies next session");
            }
        }
        Err(e) => complain(cx, &format!("Saved, but the running session could not reload: {e}")),
    }
}
