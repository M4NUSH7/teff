//! Commands whose printed output is read, not acted on: the full screen shows it as a menu.

use serde_json::Value;

use crate::protocol::{
    Control, ControlKind, ControlStop, Event, Menu, MenuAct, MenuRow, MenuSearch, PermissionMode, RowMark, TextKind,
};

use super::controls;
use super::menu::{menu_key, menu_row};
use super::primaries;
use super::settings_first;
use crate::trouble;

// [SOT:cmd:screens] The commands whose output becomes a menu in the full screen.
pub const SCREENS: &[&str] = &["waves", "git", "branches", "permissions", "help", "help commands", "help keys", "doctor"];

/// The first line of a captured `/permissions`: the mode the session is in now.
const LIVE_MODE: &str = "live mode ";

/// The stops of the mode row, in order.
const MODES: [&str; 3] = ["manual", "auto", "yolo"];

const BRANCH_COLUMNS: [&str; 7] = ["branch", "worktree", "owner", "+/-", "merged", "last commit", "neverprune"];

/// Whether the command `name` with these arguments prints a screen.
pub fn wants(name: &str, args: &str) -> bool {
    let args = args.trim();
    if args.is_empty() {
        SCREENS.contains(&name)
    } else {
        SCREENS.contains(&format!("{name} {args}").as_str())
    }
}

/// The event that tells a captured `/permissions` the live mode (the printed list has the configured one).
pub(super) fn live_mode(mode: PermissionMode) -> Event {
    Event::Text { kind: TextKind::Finding, text: format!("{LIVE_MODE}{}", mode.as_str()), done: true }
}

/// One printed item: a section title or a line of text.
enum Item {
    Section(String),
    Line(String),
}

fn items(events: &[Event]) -> Vec<Item> {
    let mut out = Vec::new();
    for event in events {
        let Event::Text { kind, text, .. } = event else { continue };
        if *kind == TextKind::Section {
            out.push(Item::Section(text.trim().to_string()));
            continue;
        }
        out.extend(text.lines().filter(|l| !l.trim().is_empty()).map(|l| Item::Line(l.trim_end().to_string())));
    }
    out
}

fn lines_of(items: &[Item]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Line(line) => Some(line.as_str()),
            Item::Section(_) => None,
        })
        .collect()
}

/// The menu a screen command's printed text makes; `None` leaves the text as it is.
pub fn menu(name: &str, events: &[Event]) -> Option<Menu> {
    let items = items(events);
    if items.is_empty() {
        return None;
    }
    let mut menu = match name {
        "permissions" => permissions(&items),
        "branches" => branches(&items),
        "doctor" => doctor(&items),
        "help" => help(&items),
        "waves" => plain("screen-waves", "Waves", &items),
        "git" => git(&items),
        _ => return None,
    };
    menu.tabs = primaries::tabs(&menu.menu);
    menu.tab = primaries::tab_at(&menu.menu);
    Some(menu)
}

fn screen(id: &str, title: &str, rows: Vec<MenuRow>) -> Menu {
    Menu {
        menu: id.into(),
        title: title.into(),
        rows,
        keys: vec![menu_key("esc", "close")],
        ..Menu::default()
    }
}

/// One row per line, each section a group.
fn plain_rows(items: &[Item]) -> Vec<MenuRow> {
    let mut group: Option<String> = None;
    let mut rows: Vec<MenuRow> = Vec::new();
    for item in items {
        match item {
            Item::Section(title) => group = Some(title.clone()),
            Item::Line(line) => {
                let mut row = menu_row(&format!("l{}", rows.len()), vec![line.clone()]);
                row.group = group.clone();
                rows.push(row);
            }
        }
    }
    rows
}

fn plain(id: &str, title: &str, items: &[Item]) -> Menu {
    screen(id, title, plain_rows(items))
}

fn is_learned_id(text: &str) -> bool {
    text.len() == 8 && text.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// A learned approval (`1a2b3c4d`) or an old rule (`legacy:2`): the id a line of the list starts with.
fn is_entry_id(text: &str) -> bool {
    is_learned_id(text) || text.strip_prefix("legacy:").is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

/// The words of a stored git setting: `per_task` reads `each task`.
fn git_words(key: &str, text: &str) -> String {
    let value = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_string()));
    settings_first::value_text(key, &value)
}

/// One row of a screen of labels and values.
fn pair(rows: &mut Vec<MenuRow>, label: &str, value: String) {
    rows.push(menu_row(&format!("l{}", rows.len()), vec![label.to_string(), value]));
}

/// `/git`: a label and a value on every row; the policy line is one row per setting.
fn git(items: &[Item]) -> Menu {
    let mut rows: Vec<MenuRow> = Vec::new();
    for line in lines_of(items) {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        match word {
            "branch" => pair(&mut rows, "Branch", rest.to_string()),
            "pending" => pair(&mut rows, "Not pushed", rest.to_string()),
            "changes" => pair(&mut rows, "Changes", rest.to_string()),
            "policy" => {
                let (settings, base) = rest.split_once(" on base ").unwrap_or((rest, ""));
                let words: Vec<&str> = settings.split_whitespace().collect();
                for chunk in words.chunks(2) {
                    let (label, key) = match chunk[0] {
                        "commit" => ("Commit", "workflow.git.commit"),
                        "push" => ("Push", "workflow.git.push"),
                        "dirty" => ("Unsaved changes", "workflow.git.dirty_tree"),
                        _ => continue,
                    };
                    if let Some(text) = chunk.get(1) {
                        pair(&mut rows, label, git_words(key, text));
                    }
                }
                if !base.is_empty() {
                    pair(&mut rows, "Kept as they are", base.trim_matches(['[', ']']).to_string());
                }
            }
            _ => {
                let mut row = menu_row(&format!("l{}", rows.len()), vec![line.to_string()]);
                row.dim = true;
                rows.push(row);
            }
        }
    }
    screen("screen-git", "Git", rows)
}

fn permissions(items: &[Item]) -> Menu {
    let mut live: Option<&str> = None;
    let mut configured: Option<&str> = None;
    let mut group: Option<String> = None;
    let mut rows: Vec<MenuRow> = Vec::new();
    for item in items {
        let line = match item {
            Item::Section(title) => {
                group = Some(title.clone());
                continue;
            }
            Item::Line(line) => line.as_str(),
        };
        if let Some(mode) = line.strip_prefix(LIVE_MODE) {
            live = Some(mode.trim());
            continue;
        }
        if line.starts_with("change with") {
            continue;
        }
        if group.as_deref() == Some("rules")
            && let Some(rest) = line.strip_prefix("mode ")
        {
            configured = rest.split_whitespace().next();
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or_default();
        let mut row = if is_entry_id(first) {
            menu_row(first, line.splitn(6, "  ").map(|c| c.trim().to_string()).collect())
        } else {
            let mut row = menu_row(&format!("l{}", rows.len()), vec![line.to_string()]);
            row.dim = line.starts_with("and ") || line.starts_with("no learned");
            row
        };
        row.group = group.clone();
        rows.push(row);
    }
    let stops: Vec<ControlStop> = MODES.iter().map(|m| ControlStop { value: (*m).into(), label: (*m).into() }).collect();
    let mode = MenuRow {
        key: "mode".into(),
        cells: vec!["Mode".into(), "what teff asks before it acts".into()],
        group: Some("rules".into()),
        control: Some(Control {
            kind: ControlKind::Slider,
            stops,
            current: live.or(configured).and_then(|m| MODES.iter().position(|s| *s == m)),
            recommended: None,
            typed: false,
            key: "enter".into(),
        }),
        ..MenuRow::default()
    };
    rows.insert(0, mode);
    let mut menu = screen("screen-permissions", "Permissions", rows);
    menu.keys = vec![menu_key("d", "remove approval"), menu_key("esc", "close")];
    menu.footer = Some("change rules with: teff config permissions.<key> <value>".into());
    menu
}

/// One branch line of `/branches`: the first column is the branch, the last the neverprune mark.
fn branch_row(line: &str) -> Option<MenuRow> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let name = *words.first()?;
    let star = words.get(1) == Some(&"*");
    let start = if star { 2 } else { 1 };
    let mark_len = match words.iter().rposition(|w| *w == "until") {
        Some(at) if words.last() == Some(&"UTC") && words.len() - at == 4 => 4,
        Some(at) if words.last() == Some(&"cleared") && words.len() - at == 2 => 2,
        _ => 1,
    };
    if words.len() < start + 4 + mark_len {
        return None;
    }
    let tail = words.len() - mark_len;
    let mut cells = vec![if star { format!("{name} *") } else { name.to_string() }];
    cells.extend(words[start..start + 4].iter().map(|w| (*w).to_string()));
    cells.push(words[start + 4..tail].join(" "));
    cells.push(words[tail..].join(" "));
    let mut row = menu_row(name, cells);
    row.control = Some(controls::toggle(mark_len > 1, "enter"));
    Some(row)
}

fn branches(items: &[Item]) -> Menu {
    let lines = lines_of(items);
    let table = lines.first().is_some_and(|l| l.starts_with("branch ") && l.contains("neverprune"));
    if !table {
        return plain("screen-branches", "Branches", items);
    }
    let mut rows: Vec<MenuRow> = Vec::new();
    for line in lines.iter().skip(1) {
        let row = match branch_row(line) {
            Some(row) => row,
            None => {
                let mut row = menu_row("", vec![(*line).to_string()]);
                row.dim = true;
                row
            }
        };
        rows.push(row);
    }
    let mut menu = screen("screen-branches", "Branches", rows);
    menu.columns = BRANCH_COLUMNS.map(String::from).to_vec();
    menu
}

/// A check line `{status}  {name}  {detail}` as a row: a mark, the check, what is wrong and the step that fixes it.
fn doctor(items: &[Item]) -> Menu {
    let mut group: Option<String> = None;
    let mut rows: Vec<MenuRow> = Vec::new();
    for item in items {
        let line = match item {
            Item::Section(title) => {
                group = Some(title.clone());
                continue;
            }
            Item::Line(line) => line.as_str(),
        };
        let key = format!("l{}", rows.len());
        let mut row = match line.split_once(char::is_whitespace).map(|(s, rest)| (s, rest.trim_start())) {
            Some((status, rest)) => {
                let (name, detail) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(n, d)| (n, d.trim_start()));
                let found = trouble::split(detail);
                let mut row = menu_row(&key, vec![name.to_string(), found.what]);
                row.hint = found.why;
                row.help = found.next;
                row.mark = match status.to_ascii_lowercase().as_str() {
                    "ok" | "pass" => RowMark::On,
                    "warn" | "warning" => RowMark::Warn,
                    "fail" | "failed" | "error" | "err" => RowMark::Fail,
                    _ => RowMark::None,
                };
                row
            }
            None => menu_row(&key, vec![line.to_string()]),
        };
        row.group = group.clone();
        rows.push(row);
    }
    screen("screen-doctor", "Help", rows)
}

/// The list of commands (lines that start with `/`) or the list of keys.
fn help(items: &[Item]) -> Menu {
    let lines = lines_of(items);
    let commands = lines.first().is_some_and(|l| l.starts_with('/'));
    let mut rows: Vec<MenuRow> = Vec::new();
    for line in lines {
        let indent = line.len() - line.trim_start().len();
        let row = match line.trim_start().split_once("  ") {
            Some((what, rest)) => menu_row(what, vec![format!("{}{what}", " ".repeat(indent)), rest.trim().to_string()]),
            None => {
                // a heading of the keys stands after a blank row, but the first
                if !commands && !rows.is_empty() {
                    let mut blank = menu_row(&format!("l{}", rows.len()), vec![String::new()]);
                    blank.dim = true;
                    rows.push(blank);
                }
                let mut row = menu_row(&format!("l{}", rows.len()), vec![line.to_string()]);
                row.dim = true;
                row
            }
        };
        rows.push(row);
    }
    if commands {
        let mut menu = screen("screen-help", "Help", rows);
        menu.search = Some(MenuSearch { query: String::new(), hint: "Search commands".into() });
        menu
    } else {
        screen("screen-help-keys", "Help", rows)
    }
}

/// The command line a key on a screen runs; `None` when the key does nothing.
pub fn act(act: &MenuAct) -> Option<String> {
    let row = act.row.as_deref()?;
    let input = act.input.as_deref();
    match (act.menu.as_str(), act.key.as_str()) {
        ("screen-permissions", "enter") if row == "mode" => match input {
            Some(mode) if MODES.contains(&mode) => Some(format!("/mode {mode}")),
            _ => None,
        },
        ("screen-permissions", "d") if is_entry_id(row) => Some(format!("/permissions remove {row}")),
        ("screen-branches", "enter") if !row.is_empty() => match input {
            Some(value @ ("true" | "false")) => Some(format!("/neverprune-{value} {row}")),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(kind: TextKind, text: &str) -> Event {
        Event::Text { kind, text: text.into(), done: true }
    }

    #[test]
    fn only_the_screen_commands_without_an_action_are_wanted() {
        assert!(wants("git", "") && wants("help", "keys") && wants("help", "commands") && wants("doctor", " "));
        assert!(!wants("permissions", "remove abc") && !wants("help", "stats") && !wants("model", ""));
    }

    #[test]
    fn a_branch_line_gives_its_branch_and_mark() {
        let on = branch_row("main *  .  s1  0/0  -  2026-12-01 chore: initial  until cleared").expect("a row");
        assert_eq!((on.key.as_str(), on.control.as_ref().and_then(|c| c.current)), ("main", Some(0)));
        let off = branch_row("feat/a  -  -  0/0  no  2026-12-01 x  -").expect("a row");
        assert_eq!((off.key.as_str(), off.control.as_ref().and_then(|c| c.current)), ("feat/a", Some(1)));
        let dated = branch_row("b  -  -  1/0  no  2026-12-01 x  until 2026-12-20 10:00 UTC").expect("a row");
        assert_eq!(dated.control.as_ref().and_then(|c| c.current), Some(0));
    }

    #[test]
    fn a_section_is_a_group_and_a_line_a_row() {
        let events = [text(TextKind::Section, "rules"), text(TextKind::Finding, "a\nb"), text(TextKind::Section, "more")];
        let menu = menu("waves", &events).expect("a menu");
        assert_eq!(menu.menu, "screen-waves");
        assert_eq!(menu.rows.len(), 2);
        assert_eq!(menu.rows[1].group.as_deref(), Some("rules"));
        assert_eq!(menu.tabs.len(), 4);
    }

    #[test]
    fn keys_run_the_command_of_their_screen() {
        let act = |menu: &str, row: &str, key: &str, input: Option<&str>| {
            super::act(&MenuAct { menu: menu.into(), row: Some(row.into()), key: key.into(), input: input.map(String::from) })
        };
        assert_eq!(act("screen-permissions", "mode", "enter", Some("auto")).as_deref(), Some("/mode auto"));
        assert_eq!(act("screen-permissions", "1a2b3c4d", "d", None).as_deref(), Some("/permissions remove 1a2b3c4d"));
        assert_eq!(act("screen-branches", "feat/a", "enter", Some("true")).as_deref(), Some("/neverprune-true feat/a"));
        assert_eq!(act("screen-permissions", "l1", "d", None), None);
        assert_eq!(act("screen-git", "l0", "enter", None), None);
    }
}
