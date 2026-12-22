//! The modal editor of a menu: its selection and cursor, choices, masking, the three drawn
//! lines, the empty input row and the chat draft that survives it.

use crossterm::event::KeyEvent;
use ratatui::style::Modifier;
use ratatui::text::Line as RLine;
use teff_core::protocol::MenuPrompt;

use super::h43::frame_rows;
use super::menu::config_menu;
use super::*;
use crate::tui::menu::MenuState;
use crate::tui::menu_editor::{self, Editor, Outcome};

fn ctrl(app: &mut App, c: char) -> Vec<Op> {
    app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL), Instant::now()).ops
}

/// An editor opened the way the menu opens one: from a prompt over the config table.
fn editor(initial: &str, choices: &[&str], secret: bool) -> Editor {
    let Some(menu) = MenuState::from_event(&config_menu(None, "0.6")) else { unreachable!() };
    let prompt = MenuPrompt {
        label: "value".into(),
        initial: initial.into(),
        secret,
        choices: choices.iter().map(|c| (*c).to_owned()).collect(),
    };
    menu_editor::open(&menu, "e", &prompt)
}

fn typed(e: &mut Editor, text: &str) {
    for c in text.chars() {
        menu_editor::on_key(e, key(KeyCode::Char(c)));
    }
}

fn plain(line: &RLine<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn reversed(line: &RLine<'_>) -> String {
    line.spans
        .iter()
        .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
        .map(|s| s.content.as_ref())
        .collect()
}

#[test]
fn a_key_with_a_prompt_opens_an_editor_with_the_rows_value_and_sends_the_text() {
    let mut app = app();
    app.full = true;
    app.on_event(&config_menu(None, "0.6"));
    assert!(press(&mut app, KeyCode::Char('e')).is_empty());
    let rows = frame_rows(&app, 80, 24);
    let at = rows.iter().position(|r| r.trim() == "value").expect("the label line");
    assert_eq!(rows[at + 1].trim(), "0.6", "{rows:?}");
    assert!(rows.iter().any(|r| r.ends_with("  save enter   cancel esc")), "{rows:?}");

    // the old value is selected: typing replaces it
    type_text(&mut app, "0.5");
    let ops = press(&mut app, KeyCode::Enter);
    assert_eq!(
        ops,
        [Op::MenuAction {
            menu: "config".into(),
            row: Some("context.compact_at".into()),
            key: "e".into(),
            input: Some("0.5".into())
        }]
    );
    // the editor is closed again, the menu is still there
    assert!(app.menu.as_ref().unwrap().editor.is_none());
    assert!(press(&mut app, KeyCode::Down).is_empty());
}

#[test]
fn a_prompt_label_takes_the_selected_rows_cells_so_it_can_show_the_bound() {
    let mut app = app();
    let mut menu = config_menu(None, "0.6");
    if let Event::Menu { rows, keys, .. } = &mut menu {
        rows[0].cells.push("(0-1)".into());
        rows[1].cells.push(String::new());
        keys[0].prompt.as_mut().unwrap().label = "{cell:0} {cell:3}".into();
    }
    app.on_event(&menu);
    press(&mut app, KeyCode::Char('e'));
    let prompt = app.menu.as_ref().unwrap().editor.clone().unwrap();
    assert_eq!(prompt.label, "context.compact_at (0-1)");
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Char('e'));
    let prompt = app.menu.as_ref().unwrap().editor.clone().unwrap();
    assert_eq!(prompt.label, "general.output_style", "no bound, no trailing space");
    assert_eq!(prompt.text, "efficient", "the initial text is the selected row's cell");
}

#[test]
fn esc_in_the_editor_cancels_only_the_editor() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "xyz");
    assert!(press(&mut app, KeyCode::Esc).is_empty());
    assert!(app.menu.is_some());
    assert!(app.menu.as_ref().unwrap().editor.is_none());
}

#[test]
fn a_secret_prompt_is_masked_and_the_text_is_still_sent() {
    let mut app = app();
    app.full = true;
    app.on_event(&Event::Menu {
        menu: "provider-add".into(),
        title: "Add provider openrouter".into(),
        columns: vec!["provider".into()],
        rows: vec![row("openrouter", &["openrouter"])],
        keys: vec![MenuKey {
            key: "enter".into(),
            label: "enter the key".into(),
            prompt: Some(MenuPrompt {
                label: "API key (hidden)".into(),
                initial: String::new(),
                secret: true,
                ..MenuPrompt::default()
            }),
        }],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: vec![],
        tab: 0,
    });
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "sk-secret");
    let rows = frame_rows(&app, 80, 24);
    let at = rows.iter().position(|r| r.trim() == "API key (hidden)").expect("the label line");
    assert_eq!(rows[at + 1].trim(), "\u{2022}".repeat(9), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("sk-secret")), "{rows:?}");
    let ops = press(&mut app, KeyCode::Enter);
    assert!(matches!(&ops[0], Op::MenuAction { input: Some(t), key, .. } if t == "sk-secret" && key == "enter"));
}

#[test]
fn menu_closed_restores_the_input() {
    let mut app = app();
    app.full = true;
    type_text(&mut app, "half a prompt");
    app.on_event(&config_menu(None, "0.6"));
    let rows = frame_rows(&app, 80, 24);
    assert!(!rows.iter().any(|r| r.contains("half a prompt")), "the menu hides the input");
    app.on_event(&Event::MenuClosed { menu: "other".into() });
    assert!(app.menu.is_some(), "another menu's close is ignored");
    app.on_event(&Event::MenuClosed { menu: "config".into() });
    assert!(app.menu.is_none());
    let rows = frame_rows(&app, 80, 24);
    assert!(rows.iter().any(|r| r.contains("half a prompt")), "{rows:?}");
}

#[test]
fn the_old_value_is_selected_and_the_first_printable_key_or_paste_replaces_it() {
    let mut e = editor("0.6", &[], false);
    assert!(e.selected && e.cursor == 3);
    typed(&mut e, "9");
    assert_eq!((e.text.as_str(), e.cursor, e.selected), ("9", 1, false));
    typed(&mut e, "8");
    assert_eq!(e.text, "98", "after the first key it inserts");

    let mut e = editor("0.6", &[], false);
    menu_editor::paste(&mut e, "0.\n75");
    assert_eq!((e.text.as_str(), e.cursor), ("0.75", 4));
}

#[test]
fn left_right_home_and_end_clear_the_selection_and_move_the_cursor() {
    for (code, cursor) in [(KeyCode::Left, 2), (KeyCode::Right, 3), (KeyCode::Home, 0), (KeyCode::End, 3)] {
        let mut e = editor("0.6", &[], false);
        assert_eq!(menu_editor::on_key(&mut e, key(code)), Outcome::Continue);
        assert!(!e.selected, "{code:?}");
        assert_eq!((e.text.as_str(), e.cursor), ("0.6", cursor), "{code:?}");
    }
}

#[test]
fn backspace_or_delete_on_a_selection_clears_it() {
    for code in [KeyCode::Backspace, KeyCode::Delete] {
        let mut e = editor("0.6", &[], false);
        menu_editor::on_key(&mut e, key(code));
        assert_eq!((e.text.as_str(), e.cursor, e.selected), ("", 0, false), "{code:?}");
    }
}

#[test]
fn the_cursor_moves_and_edits_by_character_in_the_middle_of_a_value() {
    let mut e = editor("abcdé", &[], false);
    menu_editor::on_key(&mut e, key(KeyCode::End));
    menu_editor::on_key(&mut e, key(KeyCode::Left));
    menu_editor::on_key(&mut e, key(KeyCode::Left));
    typed(&mut e, "X");
    assert_eq!((e.text.as_str(), e.cursor), ("abcXdé", 4));
    menu_editor::on_key(&mut e, key(KeyCode::Backspace));
    assert_eq!((e.text.as_str(), e.cursor), ("abcdé", 3));
    menu_editor::on_key(&mut e, key(KeyCode::Delete));
    assert_eq!((e.text.as_str(), e.cursor), ("abcé", 3), "delete removes the character under the cursor");
    menu_editor::on_key(&mut e, key(KeyCode::Home));
    menu_editor::on_key(&mut e, key(KeyCode::Backspace));
    assert_eq!((e.text.as_str(), e.cursor), ("abcé", 0), "backspace at the start does nothing");
    menu_editor::on_key(&mut e, key(KeyCode::End));
    menu_editor::on_key(&mut e, key(KeyCode::Delete));
    assert_eq!((e.text.as_str(), e.cursor), ("abcé", 4), "delete at the end does nothing");
    menu_editor::on_key(&mut e, key(KeyCode::Right));
    assert_eq!(e.cursor, 4, "right stops at the end");
    menu_editor::paste(&mut e, "\r\nZ");
    assert_eq!(e.text, "abcéZ");
    menu_editor::on_key(&mut e, key(KeyCode::Home));
    menu_editor::paste(&mut e, "--");
    assert_eq!((e.text.as_str(), e.cursor), ("--abcéZ", 2), "a paste goes in at the cursor");
}

#[test]
fn ctrl_u_clears_and_ctrl_a_and_ctrl_e_are_home_and_end() {
    let mut app = app();
    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::End);
    type_text(&mut app, "1");
    ctrl(&mut app, 'a');
    let e = app.menu.as_ref().unwrap().editor.clone().unwrap();
    assert_eq!((e.text.as_str(), e.cursor), ("0.61", 0));
    ctrl(&mut app, 'e');
    assert_eq!(app.menu.as_ref().unwrap().editor.as_ref().unwrap().cursor, 4);
    assert!(ctrl(&mut app, 'u').is_empty());
    let e = app.menu.as_ref().unwrap().editor.clone().unwrap();
    assert_eq!((e.text.as_str(), e.cursor), ("", 0));
    assert!(app.menu.is_some(), "ctrl+u does not close the menu");
}

#[test]
fn a_paste_reaches_the_editor_through_the_app_and_not_the_draft() {
    let mut app = app();
    type_text(&mut app, "draft");
    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Char('e'));
    press(&mut app, KeyCode::Home);
    app.on_paste("1\n2");
    assert_eq!(app.menu.as_ref().unwrap().editor.as_ref().unwrap().text, "120.6");
    assert_eq!(app.input.text(), "draft");
}

#[test]
fn choices_cycle_with_wrap_and_enter_sends_the_shown_choice() {
    let mut e = editor("on", &["off", "on", "auto"], false);
    assert_eq!((e.text.as_str(), e.cursor), ("on", 1), "the current value is the first shown");
    menu_editor::on_key(&mut e, key(KeyCode::Right));
    assert_eq!(e.text, "auto");
    menu_editor::on_key(&mut e, key(KeyCode::Right));
    assert_eq!(e.text, "off", "wraps forward");
    menu_editor::on_key(&mut e, key(KeyCode::Left));
    assert_eq!(e.text, "auto", "wraps back");
    typed(&mut e, "zq");
    menu_editor::paste(&mut e, "zz");
    menu_editor::on_key(&mut e, key(KeyCode::Backspace));
    assert_eq!(e.text, "auto", "printable keys, paste and backspace do nothing");
    assert_eq!(menu_editor::on_key(&mut e, key(KeyCode::Enter)), Outcome::Submit("auto".into()));

    let e = editor("elsewhere", &["off", "on"], false);
    assert_eq!(e.text, "off", "a value not in the list starts at the first choice");
}

#[test]
fn a_choice_editor_draws_the_value_between_arrows_and_sends_it_through_the_menu() {
    let mut app = app();
    app.full = true;
    let mut menu = config_menu(None, "0.6");
    if let Event::Menu { keys, .. } = &mut menu {
        let prompt = keys[0].prompt.as_mut().unwrap();
        prompt.initial = "efficient".into();
        prompt.choices = vec!["terse".into(), "efficient".into(), "verbose".into()];
    }
    app.on_event(&menu);
    press(&mut app, KeyCode::Char('e'));
    let rows = frame_rows(&app, 80, 24);
    let at = rows.iter().position(|r| r.trim() == "value").expect("the label line");
    assert_eq!(rows[at + 1].trim(), "< efficient >");
    assert!(rows.iter().any(|r| r.ends_with("  change ←/→   save enter   cancel esc")), "{rows:?}");
    press(&mut app, KeyCode::Right);
    let ops = press(&mut app, KeyCode::Enter);
    assert!(matches!(&ops[0], Op::MenuAction { input: Some(t), key, .. } if t == "verbose" && key == "e"), "{ops:?}");
}

#[test]
fn a_row_prompt_opens_on_enter_and_sends_the_key_enter() {
    let mut app = app();
    let mut menu = config_menu(None, "0.6");
    if let Event::Menu { rows, keys, .. } = &mut menu {
        rows[0].prompt = Some(MenuPrompt {
            label: "Compact at".into(),
            initial: "{cell:1}".into(),
            ..MenuPrompt::default()
        });
        keys.push(plain_key("enter", "change"));
    }
    app.on_event(&menu);
    assert!(press(&mut app, KeyCode::Enter).is_empty(), "Enter opens the editor and sends nothing");
    let e = app.menu.as_ref().unwrap().editor.clone().expect("the row's prompt");
    assert_eq!((e.key.as_str(), e.label.as_str(), e.text.as_str()), ("enter", "Compact at", "0.6"));
    type_text(&mut app, "0.4");
    let ops = press(&mut app, KeyCode::Enter);
    assert_eq!(
        ops,
        [Op::MenuAction {
            menu: "config".into(),
            row: Some("context.compact_at".into()),
            key: "enter".into(),
            input: Some("0.4".into())
        }]
    );
}

#[test]
fn the_editor_draws_three_lines_in_place_of_the_table() {
    let mut app = app();
    app.full = true;
    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Char('e'));
    let menu = app.menu.as_ref().unwrap();
    let lines = menu.lines(60, 24);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(plain(&lines[0]), "value");
    assert!(lines[0].spans[0].style.add_modifier.contains(Modifier::BOLD), "the label is bold");
    assert_eq!(plain(&lines[1]), "0.6");
    assert_eq!(reversed(&lines[1]), "0.6", "the selection is reversed");
    assert_eq!(plain(&lines[2]), "Enter saves, Esc cancels");

    let rows = frame_rows(&app, 80, 24);
    let at = rows.iter().position(|r| r.trim() == "value").expect("the label line");
    assert_eq!(rows[at + 1].trim(), "0.6", "{rows:?}");
    let keys = rows.iter().find(|r| r.contains("save enter")).expect("the keys of the editor");
    assert!(keys.ends_with("  save enter   cancel esc"), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("toggle") || r.contains("close")), "no keys of the table: {rows:?}");
    assert!(!rows.iter().any(|r| r.contains("value:")), "nothing on the input row: {rows:?}");
    assert_eq!(rows.iter().filter(|r| r.trim() == "0.6").count(), 1, "{rows:?}");
}

#[test]
fn the_cursor_is_a_reversed_block_and_a_long_value_scrolls_to_keep_it_visible() {
    let mut e = editor("abcdef", &[], false);
    menu_editor::on_key(&mut e, key(KeyCode::Home));
    menu_editor::on_key(&mut e, key(KeyCode::Right));
    let line = &menu_editor::lines(&e, 20)[1];
    assert_eq!((plain(line).as_str(), reversed(line).as_str()), ("abcdef ", "b"), "the cursor sits on b");
    menu_editor::on_key(&mut e, key(KeyCode::End));
    let line = &menu_editor::lines(&e, 20)[1];
    assert_eq!(reversed(line), " ", "at the end the cursor is a block after the text");

    let mut e = editor("0123456789abcdefghij", &[], false);
    menu_editor::on_key(&mut e, key(KeyCode::End));
    for lines in [menu_editor::lines(&e, 8), menu_editor::lines(&e, 3)] {
        let value = &lines[1];
        assert!(plain(value).chars().count() <= 8 && reversed(value) == " ", "{:?}", plain(value));
    }
    let line = &menu_editor::lines(&e, 8)[1];
    assert_eq!((plain(line).as_str(), reversed(line).as_str()), ("defghij ", " "), "the tail up to the cursor");
    menu_editor::on_key(&mut e, key(KeyCode::Home));
    assert!(plain(&menu_editor::lines(&e, 8)[1]).starts_with("01234567"));
    // the label and the hint are clipped, never wrapped
    let lines = menu_editor::lines(&e, 5);
    assert!(lines.iter().all(|l| plain(l).chars().count() <= 5), "{lines:?}");
}

#[test]
fn the_draft_and_its_cursor_survive_open_edit_save_and_close() {
    let mut app = app();
    app.full = true;
    type_text(&mut app, "half a prompt");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Left);
    let (draft, cursor) = (app.input.text(), app.input.widget().cursor());

    app.on_event(&config_menu(None, "0.6"));
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "0.4");
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Home);
    app.on_paste("pasted");
    ctrl(&mut app, 'u');
    assert_eq!((app.input.text(), app.input.widget().cursor()), (draft.clone(), cursor), "while the editor is open");
    let rows = frame_rows(&app, 80, 24);
    assert!(!rows.iter().any(|r| r.contains("half a prompt")), "the draft is hidden: {rows:?}");

    type_text(&mut app, "0.5");
    let ops = press(&mut app, KeyCode::Enter);
    assert!(matches!(&ops[0], Op::MenuAction { input: Some(t), .. } if t == "0.5"));
    app.on_event(&Event::MenuClosed { menu: "config".into() });
    assert!(app.menu.is_none());
    assert_eq!((app.input.text(), app.input.widget().cursor()), (draft, cursor), "after the save and the close");
    let rows = frame_rows(&app, 80, 24);
    assert!(rows.iter().any(|r| r.contains("half a prompt")), "{rows:?}");
}
