//! 46-02: `/settings` opens the Essentials group with seven tabs; a group word opens that group; a file-only key shows the file and the command, and a file-tier number is edited like the others.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::{Env, command, errors, finish, menu_action, menu_event, start, workflow_file};
use serde_json::json;
use teff_core::config::schema::Registry;
use teff_core::config::{self, Target};
use teff_core::protocol::{Event, FrontEnd, MenuRow};

/// The menu `/settings` opens.
const FIRST_MENU: &str = "settings";

/// The plain names of the Essentials rows, in the order of the spec.
const ESSENTIALS: [&str; 10] =
    ["Lead model", "Worker model", "Effort", "Model mix", "Process", "Commit", "Run budget", "Memory", "Decisions", "Output style"];

/// The tabs of the screen, in order.
const TABS: [&str; 7] = ["Essentials", "Models", "Work", "Git", "Context", "Screen", "Changed"];

/// The five roles whose effort the effort row shows and writes.
const ROLES: [&str; 5] = ["orchestrator", "implementor", "worker", "reviewer", "utility"];

/// `/settings` with no argument.
async fn first_view(front: &mut FrontEnd) -> Vec<Event> {
    command(front, "settings", "").await
}

/// The settings menu among `events`; a screen that is not it fails the test here.
fn the_first(events: &[Event]) -> &Event {
    menu_event(events, FIRST_MENU).unwrap_or_else(|| {
        let menus: Vec<&str> = events.iter().filter_map(|e| if let Event::Menu { menu, .. } = e { Some(menu.as_str()) } else { None }).collect();
        panic!("`/settings` opens no settings screen; the menus it opened: {menus:?}")
    })
}

/// The row whose plain name (the first cell) is `name`.
fn row_named<'a>(menu: &'a Event, name: &str) -> &'a MenuRow {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    rows.iter().find(|r| r.cells.first().is_some_and(|c| c == name)).unwrap_or_else(|| panic!("no row named {name}"))
}

fn shows(row: &MenuRow, text: &str) -> bool {
    row.cells.iter().any(|c| c == text)
}

/// The row `name` of the settings screen among `events` has a cell that reads `text`.
fn assert_shows(events: &[Event], name: &str, text: &str) {
    let r = row_named(the_first(events), name);
    assert!(shows(r, text), "the {name} row should show {text}: {r:?}");
}

/// Saves `text` on the control of the row `name`: the key the control names, the value as typed.
async fn save_text(front: &mut FrontEnd, events: &[Event], name: &str, text: &str) -> Vec<Event> {
    let r = row_named(the_first(events), name);
    let control = r.control.as_ref().unwrap_or_else(|| panic!("the {name} row has a control: {r:?}"));
    menu_action(front, FIRST_MENU, Some(r.key.as_str()), control.key.as_str(), Some(text)).await
}

/// Saves the stop of the row `name` that reads `word`, as its value or its label.
async fn save(front: &mut FrontEnd, events: &[Event], name: &str, word: &str) -> Vec<Event> {
    let r = row_named(the_first(events), name);
    let control = r.control.as_ref().unwrap_or_else(|| panic!("the {name} row has a control: {r:?}"));
    let value = control
        .stops
        .iter()
        .find(|s| s.value == word || s.label == word)
        .map(|s| s.value.clone())
        .unwrap_or_else(|| panic!("the {name} control has no stop {word}: {:?}", control.stops));
    save_text(front, events, name, &value).await
}

fn set(env: &Env, key: &str, value: &str) {
    config::set(&env.teff_home(), &env.project(), key, value, Target::Global).unwrap();
}

/// The workflow file the screen writes for a user-level change.
fn workflow(env: &Env) -> serde_json::Value {
    workflow_file(&env.home().join("workflow.toml"))
}

/// Every text a command showed: findings, footers and status notes.
fn said(events: &[Event]) -> String {
    let mut out = Vec::new();
    for event in events {
        match event {
            Event::Text { text, .. } | Event::StatusNote { text, .. } => out.push(text.clone()),
            Event::Menu { footer: Some(footer), .. } => out.push(footer.clone()),
            _ => {}
        }
    }
    out.join("\n")
}

/// Fails when a row of `menu` holds a `permissions.*` key.
fn no_permissions(menu: &Event) {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    for r in rows {
        assert!(!r.key.starts_with("permissions.") && !r.cells.iter().any(|c| c.starts_with("permissions.")), "{r:?}");
    }
}

#[tokio::test]
async fn first_view_is_the_essentials_group_with_seven_tabs() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let Event::Menu { rows, tabs, tab, .. } = the_first(&opened) else { unreachable!() };
    let names: Vec<&str> = rows.iter().map(|r| r.cells[0].as_str()).collect();
    assert_eq!(names.get(..ESSENTIALS.len()), Some(ESSENTIALS.as_slice()), "the essentials rows come first, in the order of the spec");
    assert!(names.len() > ESSENTIALS.len(), "the settings list holds every row for the screen to rank: {names:?}");
    let labels: Vec<&str> = tabs.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, TABS);
    assert_eq!(*tab, 0, "the screen opens on Essentials");
    let runs: Vec<String> = tabs.iter().map(|t| t.run.trim_start_matches('/').to_lowercase()).collect();
    let want: Vec<String> = TABS.iter().map(|t| format!("settings {}", t.to_lowercase())).collect();
    assert_eq!(runs, want, "each tab runs `/settings {{group}}`");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_advanced_key_and_screen_are_gone() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let Event::Menu { keys, .. } = the_first(&opened) else { unreachable!() };
    assert!(!keys.iter().any(|k| k.key == "a"), "no key `a`: {keys:?}");
    let pressed = menu_action(&mut front, FIRST_MENU, None, "a", None).await;
    assert!(menu_event(&pressed, "config").is_none(), "`a` opens no second screen: {pressed:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_group_word_opens_that_group() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    for (word, at) in [("essentials", 0), ("models", 1), ("work", 2), ("git", 3), ("context", 4), ("screen", 5), ("changed", 6)] {
        let opened = command(&mut front, "settings", word).await;
        let Event::Menu { tab, .. } = the_first(&opened) else { unreachable!() };
        assert_eq!(*tab, at, "/settings {word}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn query_still_opens_the_search() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "settings", "timeout").await;
    let menu = the_first(&opened);
    let Event::Menu { rows, search, .. } = menu else { unreachable!() };
    assert_eq!(search.as_ref().map(|s| s.query.as_str()), Some("timeout"));
    assert!(rows.iter().any(|r| r.key.contains("timeout") || r.hint.as_deref().is_some_and(|h| h.contains("timeout"))), "{rows:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn effort_row_agree_and_custom() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "Effort", "auto");
    for role in ROLES {
        set(&env, &format!("workflow.effort.{role}"), "high");
    }
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "Effort", "high");
    set(&env, "workflow.effort.worker", "low");
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "Effort", "custom");
    finish(front, handle).await;
}

#[tokio::test]
async fn effort_pick_writes_five_keys() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let control = row_named(the_first(&opened), "Effort").control.clone().expect("a slider");
    let words: Vec<&str> = control.stops.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(words, ["auto", "low", "medium", "high"], "`none` is not offered here");
    let picked = save(&mut front, &opened, "Effort", "low").await;
    assert!(errors(&picked).is_empty(), "{picked:?}");
    let file = workflow(&env);
    for role in ROLES {
        assert_eq!(file["effort"][role], json!("low"), "workflow.effort.{role}");
    }
    assert_shows(&picked, "Effort", "low");
    let auto = save(&mut front, &picked, "Effort", "auto").await;
    assert!(errors(&auto).is_empty(), "{auto:?}");
    let file = workflow(&env);
    for role in ROLES {
        assert!(file["effort"][role].is_null(), "auto removes workflow.effort.{role}: {file}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn budget_row_uses_money() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "Run budget", "$5.00");
    let control = row_named(the_first(&opened), "Run budget").control.clone().expect("a slider");
    assert!(!control.typed, "a number with stops offers its stops only");
    assert_eq!((control.current, control.recommended), (Some(1), Some(1)), "$5.00 is the second stop and the shipped default");
    let typed = save_text(&mut front, &opened, "Run budget", "$8").await;
    assert!(errors(&typed).is_empty(), "{typed:?}");
    assert_eq!(workflow(&env)["budget"]["session_usd"].as_f64(), Some(8.0));
    assert_shows(&typed, "Run budget", "$8.00");
    finish(front, handle).await;
}

#[tokio::test]
async fn commit_row_words() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    set(&env, "workflow.git.commit", "per_plan");
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "Commit", "each plan");
    let picked = save(&mut front, &opened, "Commit", "never").await;
    assert!(errors(&picked).is_empty(), "{picked:?}");
    assert_eq!(workflow(&env)["git"]["commit"], json!("manual"), "the stored word is written");
    assert_shows(&picked, "Commit", "never");
    finish(front, handle).await;
}

#[tokio::test]
async fn decision_source_is_not_in_the_groups() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    for word in ["essentials", "models", "work", "git", "context", "screen", "changed"] {
        let opened = command(&mut front, "settings", word).await;
        let Event::Menu { rows, .. } = the_first(&opened) else { unreachable!() };
        let names: Vec<&str> = rows.iter().map(|r| r.cells[0].as_str()).collect();
        assert!(!names.iter().any(|n| n.to_lowercase().contains("source")), "/settings {word}: {names:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn no_permissions_key_anywhere() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    no_permissions(the_first(&opened));
    for word in ["workflow", "essentials", "models", "work", "git", "context", "screen", "changed"] {
        let screen = command(&mut front, "settings", word).await;
        no_permissions(the_first(&screen));
    }
    let found = menu_action(&mut front, FIRST_MENU, None, "search", Some("permissions")).await;
    no_permissions(the_first(&found));
    finish(front, handle).await;
}

#[tokio::test]
async fn file_only_key_shows_path_and_command() {
    const KEY: &str = "hooks.event";
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let found = command(&mut front, "settings", KEY).await;
    let menu = the_first(&found);
    let Event::Menu { rows, .. } = menu else { unreachable!() };
    let file_only = rows.iter().find(|r| r.key == KEY || r.hint.as_deref() == Some(KEY)).unwrap_or_else(|| panic!("no row {KEY}"));
    assert!(file_only.cells.join(" | ").contains("set in config.toml"), "the row says which file sets it: {file_only:?}");
    assert!(file_only.prompt.is_none() && file_only.control.is_none(), "no editor behind a file-only key");
    let entered = menu_action(&mut front, FIRST_MENU, Some(file_only.key.as_str()), "enter", None).await;
    assert!(errors(&entered).is_empty(), "{entered:?}");
    assert!(menu_event(&entered, "config.pick").is_none(), "no picker either: {entered:?}");
    let text = said(&entered);
    let path = Registry::shared().get(KEY).expect("a registry row").file_path();
    assert!(text.contains(path), "the path {path}: {text}");
    assert!(text.contains(&format!("teff config {KEY} <value>")), "the command: {text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_file_tier_number_is_edited_like_the_others() {
    const KEY: &str = "workflow.kernel.plan_at";
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let found = command(&mut front, "settings", KEY).await;
    let menu = the_first(&found);
    let Event::Menu { rows, .. } = menu else { unreachable!() };
    let number = rows.iter().find(|r| r.key == KEY || r.hint.as_deref() == Some(KEY)).unwrap_or_else(|| panic!("no row {KEY}"));
    assert!(number.prompt.is_some() || number.control.is_some(), "an editor behind a file-tier number: {number:?}");
    assert!(!number.cells.join(" | ").contains("set in"), "{number:?}");
    let action = number.control.as_ref().map_or_else(|| "enter".to_string(), |c| c.key.clone());
    let set = menu_action(&mut front, FIRST_MENU, Some(number.key.as_str()), &action, Some("0.5")).await;
    assert!(errors(&set).is_empty(), "{set:?}");
    assert_eq!(workflow(&env)["kernel"]["plan_at"].as_f64(), Some(0.5));
    finish(front, handle).await;
}

#[tokio::test]
async fn model_rows_open_the_picker() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    the_first(&opened);
    for (name, key) in [("Lead model", "workflow.roles.default"), ("Worker model", "workflow.roles.worker")] {
        let id = row_named(the_first(&opened), name).key.clone();
        let picked = menu_action(&mut front, FIRST_MENU, Some(id.as_str()), "enter", None).await;
        assert!(errors(&picked).is_empty(), "{picked:?}");
        let Event::Menu { title, rows, .. } = menu_event(&picked, "config.pick").expect("the model picker") else { unreachable!() };
        assert_eq!(title, key, "the {name} row picks {key}");
        assert!(!rows.is_empty(), "the picker lists models");
        menu_action(&mut front, "config.pick", None, "esc", None).await;
        let again = first_view(&mut front).await;
        the_first(&again);
    }
    finish(front, handle).await;
}
