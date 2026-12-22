//! The empty state of a menu: status, action and CLI line in place of the table, footer and legend.

use crossterm::event::KeyCode;
use teff_core::protocol::{Event, MenuEmpty, MenuKey, MenuPrompt, Op};

use super::menu::{config_menu, draw, panel_rows};
use super::*;

fn empty_menu(rows: Vec<MenuKey>, with_rows: bool) -> Event {
    let mut menu = config_menu(None, "0.6");
    if let Event::Menu { menu: id, title, rows: shown, keys, footer, empty, .. } = &mut menu {
        *id = "mcp".into();
        *title = "MCP servers".into();
        if !with_rows {
            shown.clear();
        }
        *keys = rows;
        *footer = Some("a footer".into());
        *empty = Some(MenuEmpty {
            status: "No MCP servers yet.".into(),
            key: Some("a".into()),
            action: Some("Add a server".into()),
            cli: Some("teff mcp add <name> --command <cmd>".into()),
        });
    }
    menu
}

fn keys() -> Vec<MenuKey> {
    vec![plain_key("a", "add"), plain_key("space", "toggle"), plain_key("esc", "close")]
}

#[test]
fn an_empty_menu_draws_status_action_and_cli_line_and_no_table_footer_or_legend() {
    let mut app = app();
    app.full = true;
    app.on_event(&empty_menu(keys(), false));
    let (buffer, rows) = draw(&app, 100, 30);
    let panel = panel_rows(&buffer);
    assert!(panel[0].starts_with("MCP servers "), "the title: {panel:#?}");
    // the search row stands between the title and the status
    assert_eq!(panel[2], "No MCP servers yet.");
    assert_eq!(panel[3], "[a] Add a server");
    assert_eq!(panel[4], "or run: teff mcp add <name> --command <cmd>");
    let all = rows.join("\n");
    assert!(!all.contains("toggle") && !all.contains("close"), "no key legend: {all}");
    assert!(!all.contains("source"), "no table header: {all}");
}

#[test]
fn an_empty_menu_without_an_action_shows_only_the_status() {
    let mut app = app();
    app.full = true;
    let mut menu = empty_menu(vec![plain_key("esc", "close")], false);
    if let Event::Menu { empty, .. } = &mut menu {
        *empty = Some(MenuEmpty { status: "No skills yet.".into(), ..MenuEmpty::default() });
    }
    app.on_event(&menu);
    let (buffer, rows) = draw(&app, 100, 30);
    let panel = panel_rows(&buffer);
    assert!(panel[0].starts_with("MCP servers "), "the title: {panel:#?}");
    assert_eq!(panel[2], "No skills yet.");
    assert!(!rows.iter().any(|r| r.contains("[a]") || r.contains("or run")), "{rows:#?}");
}

#[test]
fn only_the_action_key_and_esc_act_while_the_menu_is_empty() {
    let mut app = app();
    app.on_event(&empty_menu(keys(), false));
    for code in [KeyCode::Char(' '), KeyCode::Enter, KeyCode::Char('z'), KeyCode::Char('e')] {
        assert!(press(&mut app, code).is_empty(), "{code:?} is ignored");
    }
    let ops = press(&mut app, KeyCode::Char('a'));
    assert_eq!(
        ops,
        [Op::MenuAction { menu: "mcp".into(), row: None, key: "a".into(), input: None }]
    );
    let ops = press(&mut app, KeyCode::Esc);
    assert!(matches!(&ops[0], Op::MenuAction { key, .. } if key == "esc"), "{ops:?}");
    assert!(app.menu.is_none());
}

#[test]
fn a_menu_with_rows_ignores_empty() {
    let mut app = app();
    app.full = true;
    app.on_event(&empty_menu(keys(), true));
    let (_s, rows) = draw(&app, 100, 30);
    let all = rows.join("\n");
    assert!(all.contains("context.compact_at"), "{all}");
    assert!(all.contains("add ctrl+a   toggle space"), "{all}");
    assert!(!all.contains("No MCP servers yet."), "{all}");
    let ops = press(&mut app, KeyCode::Char(' '));
    assert!(matches!(&ops[0], Op::MenuAction { key, .. } if key == "space"), "{ops:?}");
}

#[test]
fn the_action_key_with_a_prompt_opens_the_editor_instead_of_sending() {
    let mut app = app();
    let prompt = MenuPrompt { label: "command or URL".into(), ..MenuPrompt::default() };
    let listed = vec![
        MenuKey { key: "a".into(), label: "add".into(), prompt: Some(prompt) },
        plain_key("esc", "close"),
    ];
    app.on_event(&empty_menu(listed, false));
    assert!(press(&mut app, KeyCode::Char('a')).is_empty());
    assert!(app.menu.as_ref().unwrap().editor.is_some(), "the editor opened");
    type_text(&mut app, "npx srv");
    let ops = press(&mut app, KeyCode::Enter);
    assert_eq!(
        ops,
        [Op::MenuAction { menu: "mcp".into(), row: None, key: "a".into(), input: Some("npx srv".into()) }]
    );
}
