//! `/settings` (`/config`): the search box, ranking, category and changed-only, bounds, cycles,
//! pickers, writes that keep comments, and a write that reaches the next prompt.

use crate::commands_common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use commands_common::*;
use serde_json::json;
use teff_core::commands::settings_index::category_of;
use teff_core::config;
use teff_core::models::RoleModels;
use teff_core::protocol::{Event, FrontEnd, MenuRow, MenuSearch, Op};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_provider::{Provider, Secret};

/// The value and the layer cells of a row.
fn config_value(event: &Event, key: &str) -> (String, String) {
    let rows = menu_rows(event);
    let row = rows.iter().find(|r| r.0 == key).unwrap_or_else(|| panic!("no row {key}"));
    (row.1[1].clone(), row.1[2].clone())
}

fn row_of<'a>(event: &'a Event, key: &str) -> &'a MenuRow {
    let Event::Menu { rows, .. } = event else { panic!("not a menu: {event:?}") };
    rows.iter().find(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}"))
}

fn keys_of(event: &Event) -> Vec<String> {
    menu_rows(event).into_iter().map(|r| r.0).collect()
}

fn title_of(event: &Event) -> String {
    let Event::Menu { title, .. } = event else { panic!("not a menu: {event:?}") };
    title.clone()
}

fn footer_of(event: &Event) -> String {
    let Event::Menu { footer, .. } = event else { panic!("not a menu: {event:?}") };
    footer.clone().unwrap_or_default()
}

fn selected_of(event: &Event) -> Option<String> {
    let Event::Menu { selected, .. } = event else { panic!("not a menu: {event:?}") };
    selected.clone()
}

fn query_of(event: &Event) -> String {
    let Event::Menu { search, .. } = event else { panic!("not a menu: {event:?}") };
    search.as_ref().expect("a search box").query.clone()
}

/// A query typed into the screen.
async fn search(front: &mut FrontEnd, query: &str) -> Vec<Event> {
    menu_action(front, "config", None, "search", Some(query)).await
}

#[tokio::test]
async fn the_screen_opens_with_a_search_box_a_title_line_and_its_keys() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let menu = menu_event(&opened, "config").expect("a menu");
    let Event::Menu { keys, search, .. } = menu else { unreachable!() };
    assert_eq!(title_of(menu), "Settings  [all]  changed only: off");
    assert_eq!(search, &Some(MenuSearch { query: String::new(), hint: "type to search".into() }));
    let legend: Vec<String> = keys.iter().map(|k| format!("[{}] {}", k.key, k.label)).collect();
    assert_eq!(
        legend.join("  "),
        "[enter] change  [tab] changed only  [left/right] category  [ctrl+g] project/user  [esc] clear, then close"
    );
    // an empty query lists the index order: the models category first, then by key
    let rows = keys_of(menu);
    assert_eq!(rows[0], "judge.batch_timeout_ms");
    assert_eq!(selected_of(menu).as_deref(), Some("judge.batch_timeout_ms"));
    // a default row is dim and says so
    let row = row_of(menu, "workflow.budget.session_usd");
    assert!(row.dim);
    assert_eq!(row.cells, ["Session budget", "$5.00", "default", "workflow.budget.session_usd"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_footer_shows_the_description_the_allowed_values_and_where_an_edit_goes() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_advanced(&mut front).await;
    let found = search(&mut front, "compact_at").await;
    let menu = menu_event(&found, "config").unwrap();
    assert_eq!(keys_of(menu)[0], "context.compact_at");
    assert_eq!(
        footer_of(menu),
        "Share of the context window at which history is compacted [0-1] - stored 0.6 - edits go to the file that sets the key (the user file for defaults)"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn typing_narrows_and_ranks_and_a_keyword_finds_a_setting_its_title_lacks() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let all = keys_of(menu_event(&opened, "config").unwrap());

    // `judge`: the judge rows come first
    let judge = search(&mut front, "judge").await;
    let menu = menu_event(&judge, "config").unwrap();
    let keys = keys_of(menu);
    assert_eq!(keys[0], "judge.batch_timeout_ms");
    assert!(keys.len() < all.len() && !keys.iter().any(|k| k == "context.compact_at"), "{keys:?}");
    assert_eq!(selected_of(menu).as_deref(), Some("judge.batch_timeout_ms"), "the selection starts again");
    assert_eq!(query_of(menu), "judge");

    // `reviewer`: the title word first, the judge rows through their keywords after it
    let reviewer = search(&mut front, "reviewer").await;
    let keys = keys_of(menu_event(&reviewer, "config").unwrap());
    let at = |k: &str| keys.iter().position(|x| x == k).unwrap_or_else(|| panic!("{k} not found: {keys:?}"));
    assert!(at("workflow.effort.reviewer") < at("judge.mode"), "{keys:?}");

    // `bash` is no word of the title `Shell output limit`
    let bash = search(&mut front, "bash").await;
    assert_eq!(keys_of(menu_event(&bash, "config").unwrap())[0], "context.shell_output_max");

    // Backspace widens the list again
    let wide = search(&mut front, "").await;
    assert_eq!(keys_of(menu_event(&wide, "config").unwrap()), all);

    // nothing matches: no rows, no selection, the footer says so
    let none = search(&mut front, "zzzzqqqq").await;
    let menu = menu_event(&none, "config").unwrap();
    assert!(keys_of(menu).is_empty());
    assert_eq!(selected_of(menu), None);
    assert!(footer_of(menu).starts_with("no setting matches"), "{}", footer_of(menu));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_current_value_is_searched_last() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_advanced(&mut front).await;
    // `400` is no word of any title, keyword or description: only a value holds it
    let found = search(&mut front, "400").await;
    let keys = keys_of(menu_event(&found, "config").unwrap());
    assert!(keys.iter().any(|k| k == "general.resize_settle_ms"), "the value is 400: {keys:?}");
    assert!(keys.iter().any(|k| k == "context.shell_output_max"), "the value is 4000: {keys:?}");
    assert!(!keys.iter().any(|k| k == "context.compact_at"), "{keys:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn tab_keeps_the_changed_rows_only_and_tab_again_lists_everything() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let all = keys_of(menu_event(&opened, "config").unwrap());
    menu_action(&mut front, "config", Some("context.compact_at"), "enter", Some("0.5")).await;

    let changed = menu_action(&mut front, "config", Some("judge.mode"), "tab", None).await;
    let menu = menu_event(&changed, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [all]  changed only: on");
    let keys = keys_of(menu);
    assert!(keys.iter().any(|k| k == "context.compact_at") && keys.len() < all.len(), "{keys:?}");
    for row in menu_rows(menu) {
        assert_ne!(row.1[2], "default", "{}", row.0);
    }
    assert_eq!(selected_of(menu).as_deref(), Some(keys[0].as_str()));

    let again = menu_action(&mut front, "config", Some(&keys[0]), "tab", None).await;
    let menu = menu_event(&again, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [all]  changed only: off");
    assert_eq!(keys_of(menu), all);
    finish(front, handle).await;
}

#[tokio::test]
async fn left_and_right_move_the_category_and_the_query_stays() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_advanced(&mut front).await;

    let right = menu_action(&mut front, "config", Some("judge.mode"), "right", None).await;
    let menu = menu_event(&right, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [models]  changed only: off");
    let keys = keys_of(menu);
    assert!(!keys.is_empty() && keys.iter().all(|k| category_of(k) == "models"), "{keys:?}");

    let next = menu_action(&mut front, "config", None, "right", None).await;
    let menu = menu_event(&next, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [harness]  changed only: off");
    assert!(keys_of(menu).iter().all(|k| k.starts_with("harness.")));

    let back = menu_action(&mut front, "config", None, "left", None).await;
    assert_eq!(title_of(menu_event(&back, "config").unwrap()), "Settings  [models]  changed only: off");
    menu_action(&mut front, "config", None, "left", None).await;
    let wrapped = menu_action(&mut front, "config", None, "left", None).await;
    assert_eq!(title_of(menu_event(&wrapped, "config").unwrap()), "Settings  [general]  changed only: off");
    let around = menu_action(&mut front, "config", None, "right", None).await;
    assert_eq!(title_of(menu_event(&around, "config").unwrap()), "Settings  [all]  changed only: off");

    // a query inside a category
    menu_action(&mut front, "config", None, "right", None).await;
    let typed = search(&mut front, "judge").await;
    let menu = menu_event(&typed, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [models]  changed only: off");
    assert!(keys_of(menu).iter().all(|k| category_of(k) == "models"));
    finish(front, handle).await;
}

#[tokio::test]
async fn settings_opens_in_a_category_or_on_a_key_or_on_words_and_every_open_starts_clean() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let models = command(&mut front, "config", "models").await;
    let menu = menu_event(&models, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [models]  changed only: off");
    assert_eq!(query_of(menu), "");
    assert!(keys_of(menu).iter().all(|k| category_of(k) == "models"));

    // the popup's setting rows send `/settings <key>`: a tier 0 hit comes first
    let by_key = command(&mut front, "config", "context.compact_at").await;
    let menu = menu_event(&by_key, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [all]  changed only: off");
    assert_eq!(query_of(menu), "context.compact_at");
    assert_eq!(keys_of(menu)[0], "context.compact_at");
    assert_eq!(selected_of(menu).as_deref(), Some("context.compact_at"));

    let words = command(&mut front, "config", "shell output").await;
    let menu = menu_event(&words, "config").unwrap();
    assert_eq!(query_of(menu), "shell output");
    assert_eq!(keys_of(menu)[0], "context.shell_output_max");

    // a bare open forgets the earlier query, category and switch
    menu_action(&mut front, "config", None, "tab", None).await;
    let bare = open_advanced(&mut front).await;
    let menu = menu_event(&bare, "config").unwrap();
    assert_eq!(title_of(menu), "Settings  [all]  changed only: off");
    assert_eq!(query_of(menu), "");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_write_keeps_the_query_and_the_row() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_advanced(&mut front).await;
    search(&mut front, "budget").await;
    let set = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("2.5")).await;
    let menu = menu_event(&set, "config").unwrap();
    assert_eq!(query_of(menu), "budget");
    assert_eq!(selected_of(menu).as_deref(), Some("workflow.budget.session_usd"));
    assert_eq!(config_value(menu, "workflow.budget.session_usd").0, "$2.50");
    finish(front, handle).await;
}

#[tokio::test]
async fn config_shows_each_bound_and_refuses_a_value_outside_it() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let menu = menu_event(&opened, "config").unwrap();
    let Event::Menu { columns, .. } = menu else { unreachable!() };
    assert_eq!(columns, &["setting", "value", "where", "key"]);
    let row = row_of(menu, "workflow.budget.session_usd");
    assert_eq!(row.cells[3], "workflow.budget.session_usd");
    let prompt = row.prompt.clone().expect("a typed key opens the editor");
    assert_eq!(prompt.label, "Session budget (0-10000)", "the title and its bound");
    assert!(prompt.choices.is_empty());
    let row = row_of(menu, "workflow.checks.test_at_end");
    assert_eq!(row.prompt.as_ref().unwrap().label, "Run tests at the end (affected|full|off)");

    let refused = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("123124")).await;
    let err = errors(&refused);
    assert_eq!(err.len(), 1, "{refused:?}");
    assert!(err[0].contains("workflow.budget.session_usd") && err[0].contains("between 0 and 10000"), "{err:?}");
    assert!(!env.home().join("workflow.toml").exists(), "nothing written");
    assert_eq!(*models.reloads.lock().unwrap(), 0, "no reload without a write");
    assert!(menu_event(&refused, "config").is_some(), "the menu stays");

    let ok = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("2.5")).await;
    assert!(errors(&ok).is_empty(), "{ok:?}");
    assert!(findings(&ok).contains(&"applies next session".to_string()), "the budget is read at start");
    assert!(!findings(&ok).contains(&"applies now".to_string()));
    assert_eq!(*models.reloads.lock().unwrap(), 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn config_rows_leave_out_the_hidden_keys() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[providers.x]
base_url = \"https://x.example/v1\"
format = \"messages\"
key_env = \"X_API_KEY\"
",
    )
    .unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let keys: Vec<String> = menu_rows(menu_event(&opened, "config").unwrap()).into_iter().map(|r| r.0).collect();
    for hidden in ["providers.x.base_url", "providers.x.format", "permissions.mode", "permissions.deny", "permissions.ask", "permissions.allow"] {
        assert!(!keys.iter().any(|k| k == hidden), "{hidden} is a row");
    }
    assert!(keys.iter().any(|k| k == "providers.x.key_env"), "a sibling stays");
    assert!(keys.iter().any(|k| k == "workflow.checks.test_at_end"));
    // the search never finds one either
    for query in ["base url", "permissions", "format"] {
        let found = search(&mut front, query).await;
        let keys = keys_of(menu_event(&found, "config").unwrap());
        for hidden in ["providers.x.base_url", "providers.x.format", "permissions.mode", "permissions.allow"] {
            assert!(!keys.iter().any(|k| k == hidden), "{query}: {hidden} is a row");
        }
    }
    // a template key finds its concrete row by the key and by its keywords
    let found = search(&mut front, "providers.x.key_env").await;
    assert_eq!(keys_of(menu_event(&found, "config").unwrap())[0], "providers.x.key_env");
    let found = search(&mut front, "secret").await;
    assert!(keys_of(menu_event(&found, "config").unwrap()).iter().any(|k| k == "providers.x.key_env"));
    let row = menu_rows(menu_event(&found, "config").unwrap()).into_iter().find(|r| r.0 == "providers.x.key_env").unwrap();
    assert_eq!(row.1[0], "API key source");
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_a_short_choice_carries_a_cycle_and_writes_the_value_with_a_sentence() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let prompt = row_of(menu_event(&opened, "config").unwrap(), "workflow.checks.test_at_end").prompt.clone().unwrap();
    assert_eq!(prompt.choices, ["affected", "full", "off"]);
    assert_eq!(prompt.initial, "affected", "the current value");

    let chose = menu_action(&mut front, "config", Some("workflow.checks.test_at_end"), "enter", Some("full")).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert_eq!(findings(&chose)[0], "Set Run tests at the end to full (saved to user)");
    assert!(findings(&chose).contains(&"applies next session".to_string()), "the checks are read at start");
    assert!(!findings(&chose).contains(&"applies now".to_string()));
    assert_eq!(*models.reloads.lock().unwrap(), 1);
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("test_at_end = \"full\""), "{file}");
    let menu = menu_event(&chose, "config").expect("back to the screen");
    assert_eq!(config_value(menu, "workflow.checks.test_at_end").0, "full");
    assert_eq!(selected_of(menu).as_deref(), Some("workflow.checks.test_at_end"), "the row stays selected");
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_a_long_choice_opens_a_picker_that_writes_the_option_and_esc_returns() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    assert!(
        row_of(menu_event(&opened, "config").unwrap(), "workflow.ci.provider").prompt.is_none(),
        "seven options are too many to cycle"
    );

    let picker = menu_action(&mut front, "config", Some("workflow.ci.provider"), "enter", None).await;
    let menu = menu_event(&picker, "config.pick").expect("a picker");
    let Event::Menu { title, rows, selected, .. } = menu else { unreachable!() };
    assert_eq!(title, "workflow.ci.provider");
    let options: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(options, ["auto", "github-actions", "gitlab-ci", "bitbucket-pipelines", "jenkins", "command", "none"]);
    assert!(selected.is_some(), "the current value");

    // esc goes back to the screen on the same row
    let back = menu_action(&mut front, "config.pick", Some("auto"), "esc", None).await;
    let menu = menu_event(&back, "config").expect("back to the screen");
    assert_eq!(selected_of(menu).as_deref(), Some("workflow.ci.provider"));
    assert!(back.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "config.pick")));

    // enter writes the chosen option and returns
    menu_action(&mut front, "config", Some("workflow.ci.provider"), "enter", None).await;
    let chose = menu_action(&mut front, "config.pick", Some("jenkins"), "enter", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert_eq!(findings(&chose)[0], "Set CI provider to jenkins (saved to user)");
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("provider = \"jenkins\""), "{file}");
    let menu = menu_event(&chose, "config").expect("back to the screen");
    assert_eq!(config_value(menu, "workflow.ci.provider").0, "jenkins");
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_bool_and_model_keys_cycle_or_open_pickers_and_a_typed_key_carries_its_value() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    let menu = menu_event(&opened, "config").unwrap();

    // a boolean cycles true and false
    let prompt = row_of(menu, "general.update_check").prompt.clone().expect("a cycle");
    assert_eq!(prompt.choices, ["true", "false"]);
    assert_eq!(prompt.initial, "true");
    let off = menu_action(&mut front, "config", Some("general.update_check"), "enter", Some("false")).await;
    assert_eq!(findings(&off)[0], "Set Update check to false (saved to user)");

    // a number opens the editor with the old value
    let prompt = row_of(menu, "workflow.budget.session_usd").prompt.clone().expect("an editor");
    assert_eq!(prompt.initial, "$5.00");
    assert_eq!(prompt.label, "Session budget (0-10000)");
    assert!(prompt.choices.is_empty() && !prompt.secret);

    // a role list has no editor: it opens the model picker, then the bare provider/model is written as a list
    assert!(row_of(menu, "workflow.roles.worker").prompt.is_none());
    let picker = menu_action(&mut front, "config", Some("workflow.roles.worker"), "enter", None).await;
    let menu = menu_event(&picker, "config.pick").expect("a model picker");
    let Event::Menu { columns, .. } = menu else { unreachable!() };
    assert_eq!(columns[0], "model");
    assert_eq!(columns[4], "img");
    assert_eq!(menu_rows(menu).into_iter().map(|r| r.1[4].clone()).collect::<Vec<_>>(), ["-", "yes"]);
    let keys: Vec<String> = menu_rows(menu).into_iter().map(|r| r.0).collect();
    assert_eq!(keys, ["other/free-model:free", "scripted/scripted-1"]);
    let chose = menu_action(&mut front, "config.pick", Some("other/free-model:free"), "enter", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert_eq!(workflow_file(&env.home().join("workflow.toml"))["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    // a typed key sent without a value opens no picker
    let text = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", None).await;
    assert!(menu_event(&text, "config.pick").is_none());
    assert_eq!(footer_of(menu_event(&text, "config").unwrap()), "Session budget takes a typed value");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_set_through_config_is_used_by_the_next_prompt() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    let mut toml = String::new();
    for id in ["fa", "fb"] {
        toml.push_str(&format!(
            "[providers.{id}]\nbase_url = \"http://127.0.0.1:1/v1\"\nformat = \"chat_completions\"\n"
        ));
    }
    std::fs::write(env.home().join("config.toml"), toml).unwrap();
    std::fs::write(
        env.home().join("workflow.json"),
        r#"{"version": 1, "roles": {"orchestrator": ["fa/one"]}}"#,
    )
    .unwrap();

    let settings = Arc::new(config::load(&env.teff_home(), &env.project(), &env.library()).unwrap());
    let registry = teff_core::providers::registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let scripts: HashMap<String, Arc<dyn Provider>> = [
        ("one", ScriptedProvider::new(vec![text_reply("answer from one")])),
        ("two", ScriptedProvider::new(vec![text_reply("answer from two")])),
    ]
    .into_iter()
    .map(|(m, p)| (m.to_string(), Arc::new(p) as Arc<dyn Provider>))
    .collect();
    let connected = Arc::new(Mutex::new(Vec::new()));
    let seen = connected.clone();
    let models = Arc::new(RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("exhausted.json"),
        Arc::new(move |entry, model, _key| {
            seen.lock().unwrap().push(format!("{}/{}", entry.id, model.id));
            Ok(scripts[&model.id].clone())
        }),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    ));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    start(&mut front).await;

    let prompt = |front: &mut FrontEnd| {
        let ops = front.ops.clone();
        async move { ops.send(Op::UserPrompt { images: Vec::new(), text: "hi".into() }).await.unwrap() }
    };
    prompt(&mut front).await;
    let first = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(answers(&first).contains("answer from one"), "{first:?}");

    open_advanced(&mut front).await;
    // the value arrives as the editor's answer; a role list is normally picked from the model picker
    let set = menu_action(&mut front, "config", Some("workflow.roles.orchestrator"), "enter", Some("fb/two")).await;
    assert!(errors(&set).is_empty(), "{set:?}");
    assert!(findings(&set).contains(&"applies now".to_string()), "{set:?}");

    prompt(&mut front).await;
    let second = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(answers(&second).contains("answer from two"), "no restart needed: {second:?}");
    assert_eq!(*connected.lock().unwrap(), ["fa/one", "fb/two"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn config_echoes_a_credential_header_masked() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    open_advanced(&mut front).await;
    let secret = "Bearer sk-or-v1-0123456789abcdefWXYZ";
    let key = "providers.openrouter.headers.authorization";
    let set = menu_action(&mut front, "config", Some(key), "enter", Some(secret)).await;
    assert!(errors(&set).is_empty(), "{set:?}");
    let said = findings(&set);
    assert!(said[0].starts_with("Set Provider header to "), "{said:?}");
    assert!(said[0].ends_with("(saved to user)"), "{said:?}");
    assert!(said[0].contains("WXYZ") && said[0].contains('…'), "masked: {said:?}");
    assert!(!format!("{set:?}").contains(secret), "the header never reaches the transcript");
    let file = std::fs::read_to_string(env.home().join("config.toml")).unwrap();
    assert!(file.contains(secret), "the file holds the value as written: {file}");

    // a plain value is echoed as is
    let plain = menu_action(&mut front, "config", Some("context.compact_at"), "enter", Some("0.5")).await;
    assert_eq!(findings(&plain)[0], "Set Compact at to 0.5 (saved to user)");
    finish(front, handle).await;
}

#[tokio::test]
async fn config_lists_every_leaf_and_enter_writes_the_key_keeping_comments() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("workflow.toml"),
        "# my settings\nversion = 2\n[budget]\n# when to stop\nsession_usd = 6.0  # dollars per session\n",
    )
    .unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let opened = open_advanced(&mut front).await;
    let menu = menu_event(&opened, "config").expect("a menu");
    let Event::Menu { columns, rows, .. } = menu else { unreachable!() };
    assert_eq!(columns, &["setting", "value", "where", "key"]);
    assert_eq!(row_of(menu, "workflow.budget.session_usd").prompt.as_ref().unwrap().initial, "$6.00");
    assert!(rows.len() > 30, "every merged leaf, workflow keys included: {}", rows.len());
    assert!(rows.iter().any(|r| r.key.starts_with("workflow.")));
    let (value, source) = config_value(menu, "workflow.budget.session_usd");
    assert_eq!(value, "$6.00");
    assert_eq!(source, "user", "the global file sets it");

    // edit: the global file sets the key, so it is written there
    let events = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("2.5")).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let said = findings(&events);
    assert_eq!(said[0], "Set Session budget to 2.5 (saved to user)");
    assert!(said.contains(&"applies next session".to_string()), "{said:?}");
    assert!(!said.contains(&"applies now".to_string()), "{said:?}");
    assert!(!said.iter().any(|l| l.contains("next start")), "{said:?}");
    let menu = menu_event(&events, "config").expect("the menu is drawn again");
    assert_eq!(config_value(menu, "workflow.budget.session_usd").0, "$2.50");
    assert_eq!(selected_of(menu).as_deref(), Some("workflow.budget.session_usd"));

    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("# my settings"), "{file}");
    assert!(file.contains("# when to stop"), "{file}");
    assert!(file.contains("session_usd = 2.5  # dollars per session"), "{file}");
    finish(front, handle).await;
}

#[tokio::test]
async fn config_validates_before_writing_and_ctrl_g_switches_to_the_project_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_advanced(&mut front).await;

    // a value the key does not accept is refused and nothing is written
    let bad = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("plenty")).await;
    assert!(!errors(&bad).is_empty(), "{bad:?}");
    assert!(!env.home().join("workflow.toml").exists());
    assert!(menu_event(&bad, "config").is_some(), "the menu stays");

    // ctrl+g: the next edit goes to the project's file
    let toggled = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "ctrl+g", None).await;
    let menu = menu_event(&toggled, "config").unwrap();
    assert!(footer_of(menu).ends_with("edits go to the project file (.teff/)"), "{}", footer_of(menu));
    assert_eq!(selected_of(menu).as_deref(), Some("workflow.budget.session_usd"), "the row stays");
    let edited = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("1.5")).await;
    assert!(errors(&edited).is_empty(), "{edited:?}");
    assert_eq!(findings(&edited)[0], "Set Session budget to 1.5 (saved to project)");
    let project_file = std::fs::read_to_string(env.root.join(".teff/workflow.toml")).unwrap();
    assert!(project_file.contains("session_usd = 1.5"), "{project_file}");
    assert!(!env.home().join("workflow.toml").exists(), "the global file was not touched");
    let (value, source) = config_value(menu_event(&edited, "config").unwrap(), "workflow.budget.session_usd");
    assert_eq!(value, "$1.50");
    assert_eq!(source, "project");

    // ctrl+g again: back to the user file
    let flipped = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "ctrl+g", None).await;
    assert!(footer_of(menu_event(&flipped, "config").unwrap()).ends_with("edits go to the user file"));
    let again = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("2.5")).await;
    assert_eq!(findings(&again)[0], "Set Session budget to 2.5 (saved to user)");
    assert!(env.home().join("workflow.toml").exists());

    // a key of the approved surface written to the project file says approval is coming
    menu_action(&mut front, "config", Some("workflow.checks.test_at_end"), "ctrl+g", None).await;
    let hooky = menu_action(&mut front, "config", Some("workflow.checks.test_at_end"), "enter", Some("full")).await;
    assert!(
        findings(&hooky).iter().any(|l| l.contains("approval will be asked at next start")),
        "{hooky:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn search_tab_and_category_keys_filter_the_loaded_list_without_reading_the_files_again() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    let file = env.home().join("workflow.toml");
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 6.0\n").unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_advanced(&mut front).await;
    assert_eq!(config_value(menu_event(&opened, "config").unwrap(), "workflow.budget.session_usd").0, "$6.00");

    // the file changes behind the screen: a key press that only filters does not see it
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 9.0\n").unwrap();
    let mut query = String::new();
    for c in "budget".chars() {
        query.push(c);
        let found = search(&mut front, &query).await;
        let menu = menu_event(&found, "config").unwrap();
        assert_eq!(config_value(menu, "workflow.budget.session_usd").0, "$6.00", "the list was loaded once: {query}");
    }
    let tab = menu_action(&mut front, "config", None, "tab", None).await;
    let tab_menu = menu_event(&tab, "config").unwrap();
    assert_eq!(config_value(tab_menu, "workflow.budget.session_usd").0, "$6.00", "the cached value stays");
    menu_action(&mut front, "config", None, "tab", None).await;
    let right = menu_action(&mut front, "config", None, "right", None).await;
    assert!(menu_event(&right, "config").is_some());
    menu_action(&mut front, "config", None, "left", None).await;

    // a write loads the layers again, and so does a fresh open
    let set = menu_action(&mut front, "config", Some("workflow.budget.session_usd"), "enter", Some("2.5")).await;
    assert_eq!(config_value(menu_event(&set, "config").unwrap(), "workflow.budget.session_usd").0, "$2.50");
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 7.0\n").unwrap();
    let reopened = command(&mut front, "config", "workflow.budget.session_usd").await;
    assert_eq!(config_value(menu_event(&reopened, "config").unwrap(), "workflow.budget.session_usd").0, "$7.00");
    finish(front, handle).await;
}
