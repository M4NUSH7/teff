//! 46-02: `/settings` opens twelve controls; `a` opens the advanced view; a file-only key shows the file and the command.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;

use commands_common::{Env, OverrideModels, command, errors, finish, menu_action, menu_event, open_advanced, start, workflow_file};
use serde_json::json;
use teff_core::commands::settings_first::{FIRST_MENU, controls};
use teff_core::commands::settings_index::CHIPS;
use teff_core::config::schema::Registry;
use teff_core::config::{self, Target};
use teff_core::judge_source::{Chosen, SourceState};
use teff_core::protocol::{Event, FrontEnd, MenuRow};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};

/// The control ids in the order of Behaviour 1 of the spec.
const CONTROLS: [&str; 12] =
    ["profile", "lead", "worker", "effort", "budget", "decisions", "source", "memory", "process", "commit", "style", "screen"];

/// The five roles whose effort the effort row shows and writes.
const ROLES: [&str; 5] = ["orchestrator", "implementor", "worker", "reviewer", "utility"];

/// A session whose decision source state the test can fill.
fn source_session(env: &Env) -> (FrontEnd, SessionHandle, Arc<SourceState>) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let state = Arc::new(SourceState::default());
    let put = state.clone();
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        b.put(put);
    });
    (front, handle, state)
}

/// `/settings` with no argument.
async fn first_view(front: &mut FrontEnd) -> Vec<Event> {
    command(front, "settings", "").await
}

/// The first view among `events`; a screen that is not it fails the test here.
fn the_first(events: &[Event]) -> &Event {
    menu_event(events, FIRST_MENU).unwrap_or_else(|| {
        let menus: Vec<&str> = events.iter().filter_map(|e| if let Event::Menu { menu, .. } = e { Some(menu.as_str()) } else { None }).collect();
        panic!("`/settings` opens no first view; the menus it opened: {menus:?}")
    })
}

fn row<'a>(menu: &'a Event, id: &str) -> &'a MenuRow {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    rows.iter().find(|r| r.key == id).unwrap_or_else(|| panic!("no row {id}"))
}

fn shows(row: &MenuRow, text: &str) -> bool {
    row.cells.iter().any(|c| c == text)
}

/// The row `id` of the first view among `events` has a cell that reads `text`.
fn assert_shows(events: &[Event], id: &str, text: &str) {
    let r = row(the_first(events), id);
    assert!(shows(r, text), "the {id} row should show {text}: {r:?}");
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
async fn first_view_has_twelve_controls() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let Event::Menu { rows, .. } = the_first(&opened) else { unreachable!() };
    let ids: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(ids, CONTROLS, "twelve rows, in the order of the spec");
    let list = controls();
    let listed: Vec<&str> = list.iter().map(|c| c.id).collect();
    assert_eq!(listed, CONTROLS, "`controls()` lists the same ids");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_key_is_named_and_opens_advanced() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let Event::Menu { keys, .. } = the_first(&opened) else { unreachable!() };
    assert!(keys.iter().any(|k| k.key == "a"), "the keys name `a`: {keys:?}");
    let advanced = menu_action(&mut front, FIRST_MENU, None, "a", None).await;
    assert!(errors(&advanced).is_empty(), "{advanced:?}");
    let menu = menu_event(&advanced, "config").expect("the advanced menu");
    let Event::Menu { rows, search, .. } = menu else { unreachable!() };
    assert_eq!(search.as_ref().map(|s| s.query.as_str()), Some(""), "an empty query");
    assert!(rows.len() > 50, "the full row list, not twelve: {}", rows.len());
    for key in ["workflow.profile", "judge.mode", "workflow.budget.session_usd"] {
        assert!(rows.iter().any(|r| r.key == key), "no row {key}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn query_still_opens_advanced() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "settings", "timeout").await;
    assert!(menu_event(&opened, FIRST_MENU).is_none(), "a query skips the first view");
    let menu = menu_event(&opened, "config").expect("the advanced menu");
    let Event::Menu { rows, search, .. } = menu else { unreachable!() };
    assert_eq!(search.as_ref().map(|s| s.query.as_str()), Some("timeout"));
    assert!(rows.iter().any(|r| r.key.contains("timeout")), "{rows:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn effort_row_agree_and_custom() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "effort", "auto");
    for role in ROLES {
        set(&env, &format!("workflow.effort.{role}"), "high");
    }
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "effort", "high");
    set(&env, "workflow.effort.worker", "low");
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "effort", "custom");
    finish(front, handle).await;
}

#[tokio::test]
async fn effort_pick_writes_five_keys() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    let prompt = row(the_first(&opened), "effort").prompt.clone().expect("a cycle");
    assert!(["auto", "low", "medium", "high"].iter().all(|w| prompt.choices.iter().any(|c| c == w)), "{:?}", prompt.choices);
    assert!(!prompt.choices.iter().any(|c| c == "none"), "`none` is not offered here");
    let picked = menu_action(&mut front, FIRST_MENU, Some("effort"), "enter", Some("low")).await;
    assert!(errors(&picked).is_empty(), "{picked:?}");
    let file = workflow(&env);
    for role in ROLES {
        assert_eq!(file["effort"][role], json!("low"), "workflow.effort.{role}");
    }
    assert_shows(&picked, "effort", "low");
    let auto = menu_action(&mut front, FIRST_MENU, Some("effort"), "enter", Some("auto")).await;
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
    assert_shows(&opened, "budget", "$5.00");
    let typed = menu_action(&mut front, FIRST_MENU, Some("budget"), "enter", Some("$8")).await;
    assert!(errors(&typed).is_empty(), "{typed:?}");
    assert_eq!(workflow(&env)["budget"]["session_usd"].as_f64(), Some(8.0));
    assert_shows(&typed, "budget", "$8.00");
    finish(front, handle).await;
}

#[tokio::test]
async fn commit_row_words() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    set(&env, "workflow.git.commit", "per_plan");
    let opened = first_view(&mut front).await;
    assert_shows(&opened, "commit", "each plan");
    let picked = menu_action(&mut front, FIRST_MENU, Some("commit"), "enter", Some("never")).await;
    assert!(errors(&picked).is_empty(), "{picked:?}");
    assert_eq!(workflow(&env)["git"]["commit"], json!("manual"), "the stored word is written");
    assert_shows(&picked, "commit", "never");
    finish(front, handle).await;
}

#[tokio::test]
async fn decision_source_read_only_with_one_source() {
    let env = Env::new();
    let (mut front, handle, state) = source_session(&env);
    start(&mut front).await;
    state.set_in_use(Some(Chosen { provider: "openrouter".into(), model: "jev-latest".into(), path: None }));
    let opened = first_view(&mut front).await;
    let source = row(the_first(&opened), "source");
    assert!(source.prompt.is_none(), "one source: the row is not editable");
    let text = source.cells.join(" | ");
    assert!(text.contains("only one source is configured"), "{text}");
    menu_action(&mut front, FIRST_MENU, Some("source"), "enter", Some("google")).await;
    let written = std::fs::read_to_string(env.home().join("config.toml")).unwrap_or_default();
    assert!(!written.contains("source"), "nothing was written: {written}");
    finish(front, handle).await;
}

#[tokio::test]
async fn no_permissions_key_anywhere() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    no_permissions(the_first(&opened));
    let mut screen = menu_action(&mut front, FIRST_MENU, None, "a", None).await;
    for _ in 0..CHIPS.len() {
        no_permissions(menu_event(&screen, "config").expect("the advanced menu"));
        screen = menu_action(&mut front, "config", None, "right", None).await;
    }
    let found = menu_action(&mut front, "config", None, "search", Some("permissions")).await;
    no_permissions(menu_event(&found, "config").expect("the search result"));
    assert!(!CHIPS.iter().any(|c| c.contains("permissions")), "{CHIPS:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn file_only_key_shows_path_and_command() {
    const KEY: &str = "workflow.kernel.plan_at";
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let menu = menu_event(&opened, "config").expect("the advanced menu");
    let file_only = row(menu, KEY);
    assert_eq!(file_only.cells[1], "file", "the value cell of a file-only key: {file_only:?}");
    assert!(file_only.prompt.is_none(), "no editor behind a file-only key");
    let found = menu_action(&mut front, "config", None, "search", Some("plan_at")).await;
    row(menu_event(&found, "config").expect("the search result"), KEY);
    let entered = menu_action(&mut front, "config", Some(KEY), "enter", None).await;
    assert!(errors(&entered).is_empty(), "{entered:?}");
    assert!(menu_event(&entered, "config.pick").is_none(), "no picker either: {entered:?}");
    let text = said(&entered);
    let path = Registry::shared().get(KEY).expect("a registry row").file_path();
    assert!(text.contains(path), "the path {path}: {text}");
    assert!(text.contains(&format!("teff config {KEY} <value>")), "the command: {text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_rows_open_the_picker() {
    let env = Env::new();
    let (mut front, handle, _) = commands_common::override_session(&env);
    start(&mut front).await;
    let opened = first_view(&mut front).await;
    the_first(&opened);
    for (id, key) in [("lead", "workflow.roles.default"), ("worker", "workflow.roles.worker")] {
        let picked = menu_action(&mut front, FIRST_MENU, Some(id), "enter", None).await;
        assert!(errors(&picked).is_empty(), "{picked:?}");
        let Event::Menu { title, rows, .. } = menu_event(&picked, "config.pick").expect("the model picker") else { unreachable!() };
        assert_eq!(title, key, "the {id} row picks {key}");
        assert!(!rows.is_empty(), "the picker lists models");
        menu_action(&mut front, "config.pick", None, "esc", None).await;
        let again = first_view(&mut front).await;
        the_first(&again);
    }
    finish(front, handle).await;
}
