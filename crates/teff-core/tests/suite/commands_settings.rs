//! `/settings` (`/config`): the search box and its ranking, the group tabs and the Changed tab, bounds, controls,
//! pickers, writes that keep comments, and a write that reaches the next prompt.

use crate::commands_common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use commands_common::*;
use serde_json::json;
use teff_core::config;
use teff_core::models::RoleModels;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_provider::{Provider, Secret};

const BUDGET: &str = "workflow.budget.session_usd";

/// The settings screen among `events`.
fn screen(events: &[Event]) -> &Event {
    menu_event(events, SETTINGS_MENU).unwrap_or_else(|| panic!("no settings screen: {events:?}"))
}

fn has(event: &Event, key: &str) -> bool {
    find_setting(event, key).is_some()
}

fn pos(event: &Event, key: &str) -> usize {
    setting_pos(event, key).unwrap_or_else(|| panic!("no row for {key}: {event:?}"))
}

fn first_key(event: &Event) -> Option<String> {
    let Event::Menu { rows, .. } = event else { panic!("not a menu: {event:?}") };
    rows.first().map(|r| r.key.clone())
}

fn row_count(event: &Event) -> usize {
    let Event::Menu { rows, .. } = event else { panic!("not a menu: {event:?}") };
    rows.len()
}

fn selected_of(event: &Event) -> Option<String> {
    let Event::Menu { selected, .. } = event else { panic!("not a menu: {event:?}") };
    selected.clone()
}

fn query_of(event: &Event) -> String {
    let Event::Menu { search, .. } = event else { panic!("not a menu: {event:?}") };
    search.as_ref().expect("a search box").query.clone()
}

fn scope_label(event: &Event) -> String {
    let Event::Menu { keys, .. } = event else { panic!("not a menu: {event:?}") };
    keys.iter().find(|k| k.key == "ctrl+g").map(|k| k.label.clone()).unwrap_or_default()
}

/// A write says `<label> is now <value>, for <this project or all projects>`; the value is in words, so it is not compared.
fn is_set(sentence: &str, _value: &str, scope: &str) -> bool {
    let place = if scope == "user" { "for all projects" } else { "for this project" };
    sentence.contains(" is now ") && sentence.contains(place) && !sentence.contains("saved to")
}

/// The key the settings screen gives the row of the config key `key`.
async fn row_key(front: &mut FrontEnd, key: &str) -> String {
    let found = open_setting(front, key).await;
    setting_row(screen(&found), key).key.clone()
}

/// A query typed into the screen.
async fn search(front: &mut FrontEnd, query: &str) -> Vec<Event> {
    menu_action(front, SETTINGS_MENU, None, "search", Some(query)).await
}

#[tokio::test]
async fn the_search_opens_with_a_search_box_the_scope_key_and_a_row_per_match() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_setting(&mut front, "budget").await;
    let menu = screen(&opened);
    assert_eq!(query_of(menu), "budget");
    assert_eq!(scope_label(menu), "saved for you");
    // a row that holds its default is not marked changed and shows its value in words
    let row = setting_row(menu, BUDGET);
    assert!(!row.changed, "{row:?}");
    assert!(row_shows(row, "$5.00"), "{row:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_row_carries_the_help_and_the_value_in_words() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let found = open_setting(&mut front, "compact_at").await;
    let menu = screen(&found);
    let row = setting_row(menu, "context.compact_at");
    let help = format!("{:?} {:?}", row.help, menu);
    assert!(help.contains("Share of the context window at which history is compacted"), "{row:?}");
    assert!(row_shows(row, "60%"), "the ratio shows as a percent: {row:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn typing_narrows_and_ranks_and_a_keyword_finds_a_setting_its_title_lacks() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    open_setting(&mut front, "").await;

    // `judge`: the screen's own rows come first, then the other judge settings
    let judge = search(&mut front, "judge").await;
    let menu = screen(&judge);
    assert!(has(menu, "judge.batch_timeout_ms") && has(menu, "judge.mode"));
    assert!(!has(menu, "context.compact_at"));
    assert!(pos(menu, "judge.mode") < pos(menu, "judge.batch_timeout_ms"), "the group row first");
    assert_eq!(selected_of(menu), first_key(menu), "the selection starts again");
    assert_eq!(query_of(menu), "judge");

    // `reviewer`: the title word first, the judge row through its keywords after it
    let reviewer = search(&mut front, "reviewer").await;
    let menu = screen(&reviewer);
    assert!(pos(menu, "workflow.roles.reviewer") < pos(menu, "judge.mode"));

    // `bash` is no word of the title `Shell output limit`
    let bash = search(&mut front, "bash").await;
    assert!(has(screen(&bash), "context.shell_output_max"));

    // nothing matches: no rows, no selection
    let none = search(&mut front, "zzzzqqqq").await;
    let menu = screen(&none);
    assert_eq!(row_count(menu), 0);
    assert_eq!(selected_of(menu), None);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_current_value_is_searched_last() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    // `400` is no word of any title, keyword or description: only a value holds it
    let found = open_setting(&mut front, "400").await;
    let menu = screen(&found);
    assert!(has(menu, "general.resize_settle_ms"), "the value is 400");
    assert!(has(menu, "context.shell_output_max"), "the value is 4000");
    assert!(!has(menu, "context.compact_at"));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_changed_tab_lists_only_the_rows_that_differ() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    save_setting(&mut front, "context.compact_at", "0.5").await;

    let changed = open_setting(&mut front, "changed").await;
    let menu = screen(&changed);
    let Event::Menu { rows, tabs, tab, .. } = menu else { unreachable!() };
    assert_eq!(tabs.get(*tab).map(|t| t.label.as_str()), Some("Changed"));
    assert!(has(menu, "context.compact_at"), "{rows:?}");
    assert!(!has(menu, "judge.mode"), "a default is not listed");
    assert!(rows.iter().all(|r| r.changed), "{rows:?}");
    assert_eq!(selected_of(menu), first_key(menu));

    save_setting(&mut front, "judge.cascade", "false").await;
    let more = open_setting(&mut front, "changed").await;
    let menu = screen(&more);
    assert!(has(menu, "context.compact_at") && has(menu, "judge.cascade"));
    assert_eq!(row_count(menu), 2);
    finish(front, handle).await;
}

#[tokio::test]
async fn each_tab_opens_its_group_with_the_rows_of_the_table() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    for (word, at, first) in [
        ("essentials", 0, "Lead model"),
        ("models", 1, "Lead model"),
        ("work", 2, "Process"),
        ("git", 3, "Let teff use git"),
        ("context", 4, "Memory"),
        ("screen", 5, "Output style"),
    ] {
        let opened = open_setting(&mut front, word).await;
        let Event::Menu { tab, tabs, rows, .. } = screen(&opened) else { unreachable!() };
        assert_eq!((tabs.len(), *tab), (7, at), "/settings {word}");
        assert_eq!(rows[0].cells[0].trim(), first, "/settings {word}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn settings_opens_in_a_group_or_on_a_key_or_on_words_and_every_open_starts_clean() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    // a group word opens that group of the settings screen
    let models = command(&mut front, "config", "models").await;
    let Some(Event::Menu { tabs, tab, .. }) = menu_event(&models, SETTINGS_MENU) else { panic!("no settings screen: {models:?}") };
    assert_eq!((tabs.len(), *tab), (7, 1), "the Models tab of seven");

    // the popup's setting rows send `/settings <key>`: the key's row comes first
    let by_key = command(&mut front, "config", "context.compact_at").await;
    let menu = screen(&by_key);
    assert_eq!(query_of(menu), "context.compact_at");
    assert_eq!(setting_pos(menu, "context.compact_at"), Some(0));
    assert_eq!(selected_of(menu), first_key(menu));

    let words = command(&mut front, "config", "shell output").await;
    let menu = screen(&words);
    assert_eq!(query_of(menu), "shell output");
    assert!(has(menu, "context.shell_output_max"));

    // a bare open forgets the earlier query: it is the Essentials group again
    command(&mut front, "config", "changed").await;
    let bare = command(&mut front, "config", "").await;
    let Some(Event::Menu { tab, .. }) = menu_event(&bare, SETTINGS_MENU) else { panic!("no settings screen: {bare:?}") };
    assert_eq!(*tab, 0);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_write_keeps_the_query_and_the_row() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let found = open_setting(&mut front, "budget").await;
    let set = save_setting_in(&mut front, &found, BUDGET, "2.5").await;
    let menu = screen(&set);
    assert_eq!(query_of(menu), "budget");
    let row = setting_row(menu, BUDGET);
    assert_eq!(selected_of(menu).as_deref(), Some(row.key.as_str()));
    assert!(row_shows(row, "$2.50"), "{row:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_row_shows_its_control_and_a_value_outside_the_bound_is_refused() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    let found = open_setting(&mut front, BUDGET).await;
    let row = setting_row(screen(&found), BUDGET);
    let control = row.control.as_ref().expect("a number with stops is a slider");
    assert!(!control.typed, "a number with stops offers its stops only");
    assert_eq!(control.current, Some(1), "$5.00 is the second stop");

    let tests = open_setting(&mut front, "workflow.checks.test_at_end").await;
    let row = setting_row(screen(&tests), "workflow.checks.test_at_end");
    let stops: Vec<&str> = row.control.as_ref().expect("three words are a slider").stops.iter().map(|s| s.value.as_str()).collect();
    assert_eq!(stops, ["affected", "full", "off"]);
    assert_eq!(row.prompt.as_ref().expect("the inline editor stays").choices, ["affected", "full", "off"]);

    let refused = save_setting_in(&mut front, &found, BUDGET, "123124").await;
    let err = errors(&refused);
    assert_eq!(err.len(), 1, "{refused:?}");
    assert!(err[0].contains(BUDGET) && err[0].contains("between 0 and 10000"), "{err:?}");
    assert!(!env.home().join("workflow.toml").exists(), "nothing written");
    assert_eq!(*models.reloads.lock().unwrap(), 0, "no reload without a write");
    assert!(menu_event(&refused, SETTINGS_MENU).is_some(), "the screen stays");

    let ok = save_setting_in(&mut front, &found, BUDGET, "2.5").await;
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
    let hidden_keys = ["providers.x.base_url", "providers.x.format", "permissions.mode", "permissions.deny", "permissions.ask", "permissions.allow"];
    // a search for the key itself finds no row, and neither does a word of it
    let mut queries: Vec<&str> = hidden_keys.to_vec();
    queries.extend(["base url", "permissions", "format"]);
    for query in queries {
        let found = open_setting(&mut front, query).await;
        let Some(menu) = menu_event(&found, SETTINGS_MENU) else { continue };
        for hidden in hidden_keys {
            assert!(!has(menu, hidden), "{query}: {hidden} is a row");
        }
    }
    // a template key finds its concrete row by the key and by its keywords
    let found = open_setting(&mut front, "providers.x.key_env").await;
    let menu = screen(&found);
    assert_eq!(setting_pos(menu, "providers.x.key_env"), Some(0));
    assert_eq!(setting_row(menu, "providers.x.key_env").cells[0], "API key source");
    let found = search(&mut front, "secret").await;
    assert!(has(screen(&found), "providers.x.key_env"));
    let found = open_setting(&mut front, "workflow.checks.test_at_end").await;
    assert!(has(screen(&found), "workflow.checks.test_at_end"));
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_a_short_choice_carries_a_cycle_and_writes_the_value_with_a_sentence() {
    const KEY: &str = "workflow.checks.test_at_end";
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    let found = open_setting(&mut front, KEY).await;
    let row = setting_row(screen(&found), KEY);
    let prompt = row.prompt.clone().unwrap();
    assert_eq!(prompt.choices, ["affected", "full", "off"]);
    assert_eq!(prompt.initial, "affected", "the current value");
    assert_eq!(row.control.as_ref().map(|c| c.current), Some(Some(0)), "the slider starts on the current value");
    let row_key = row.key.clone();

    let chose = save_setting_in(&mut front, &found, KEY, "full").await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert!(is_set(&findings(&chose)[0], "full", "user"), "{chose:?}");
    assert!(findings(&chose).contains(&"applies next session".to_string()), "the checks are read at start");
    assert!(!findings(&chose).contains(&"applies now".to_string()));
    assert_eq!(*models.reloads.lock().unwrap(), 1);
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("test_at_end = \"full\""), "{file}");
    let menu = screen(&chose);
    assert!(row_shows(setting_row(menu, KEY), "full"), "back to the screen with the new value");
    assert_eq!(selected_of(menu).as_deref(), Some(row_key.as_str()), "the row stays selected");
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_a_long_choice_opens_a_picker_that_writes_the_option_and_esc_returns() {
    const KEY: &str = "workflow.ci.provider";
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let found = open_setting(&mut front, KEY).await;
    let row = setting_row(screen(&found), KEY);
    assert!(row.prompt.is_none() && row.control.is_none(), "seven options are too many to cycle or slide");
    let row_key = row.key.clone();

    let picker = menu_action(&mut front, SETTINGS_MENU, Some(row_key.as_str()), "enter", None).await;
    let menu = menu_event(&picker, "config.pick").expect("a picker");
    let Event::Menu { title, rows, selected, .. } = menu else { unreachable!() };
    assert_eq!(title, KEY);
    let options: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(options, ["auto", "github-actions", "gitlab-ci", "bitbucket-pipelines", "jenkins", "command", "none"]);
    assert!(selected.is_some(), "the current value");

    // esc goes back to the screen on the same row
    let back = menu_action(&mut front, "config.pick", Some("auto"), "esc", None).await;
    let menu = screen(&back);
    assert_eq!(selected_of(menu).as_deref(), Some(row_key.as_str()));
    assert!(back.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "config.pick")));

    // enter writes the chosen option and returns
    menu_action(&mut front, SETTINGS_MENU, Some(row_key.as_str()), "enter", None).await;
    let chose = menu_action(&mut front, "config.pick", Some("jenkins"), "enter", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert!(is_set(&findings(&chose)[0], "jenkins", "user"), "{chose:?}");
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("provider = \"jenkins\""), "{file}");
    assert!(row_shows(setting_row(screen(&chose), KEY), "jenkins"));
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_bool_and_model_keys_cycle_or_open_pickers_and_a_typed_key_carries_its_value() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    // a boolean is a toggle and still cycles true and false inline
    let found = open_setting(&mut front, "judge.cascade").await;
    let row = setting_row(screen(&found), "judge.cascade");
    let prompt = row.prompt.clone().expect("a cycle");
    assert_eq!(prompt.choices, ["true", "false"]);
    assert_eq!(prompt.initial, "true");
    let control = row.control.as_ref().expect("a toggle");
    let words: Vec<(&str, &str)> = control.stops.iter().map(|s| (s.value.as_str(), s.label.as_str())).collect();
    assert_eq!(words, [("true", "on"), ("false", "off")]);
    let off = save_setting_in(&mut front, &found, "judge.cascade", "false").await;
    assert!(is_set(&findings(&off)[0], "false", "user"), "{off:?}");

    // a number with stops is a slider on its stops
    let found = open_setting(&mut front, BUDGET).await;
    let row = setting_row(screen(&found), BUDGET);
    assert!(row_shows(row, "$5.00"));
    assert!(row.control.as_ref().is_some_and(|c| !c.typed && !c.stops.is_empty()));

    // a role list has no editor: it opens the model picker, then the bare provider/model is written as a list
    let found = open_setting(&mut front, "workflow.roles.worker").await;
    let row = setting_row(screen(&found), "workflow.roles.worker");
    assert!(row.prompt.is_none());
    let worker_key = row.key.clone();
    let picker = menu_action(&mut front, SETTINGS_MENU, Some(worker_key.as_str()), "enter", None).await;
    let menu = menu_event(&picker, "config.pick").expect("a model picker");
    let Event::Menu { columns, .. } = menu else { unreachable!() };
    assert!(columns.is_empty() || columns.iter().all(|c| !c.is_empty()), "{columns:?}");
    let keys: Vec<String> = menu_rows(menu).into_iter().map(|r| r.0).collect();
    assert_eq!(keys, ["other/free-model:free", "scripted/scripted-1"]);
    let chose = menu_action(&mut front, "config.pick", Some("other/free-model:free"), "enter", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    assert_eq!(workflow_file(&env.home().join("workflow.toml"))["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    // a typed key sent without a value opens no picker
    let budget_key = row_key(&mut front, BUDGET).await;
    let text = menu_action(&mut front, SETTINGS_MENU, Some(budget_key.as_str()), "enter", None).await;
    assert!(menu_event(&text, "config.pick").is_none());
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

    // the value arrives as the editor's answer; a role list is normally picked from the model picker
    let set = save_setting(&mut front, "workflow.roles.orchestrator", "fb/two").await;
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
    open_setting(&mut front, "").await;
    let secret = "Bearer sk-or-v1-0123456789abcdefWXYZ";
    let key = "providers.openrouter.headers.authorization";
    let set = menu_action(&mut front, SETTINGS_MENU, Some(key), "enter", Some(secret)).await;
    assert!(errors(&set).is_empty(), "{set:?}");
    let said = findings(&set);
    assert!(said[0].starts_with("Provider header is now ") && said[0].contains("for all projects"), "{said:?}");
    assert!(said[0].contains("WXYZ") && said[0].contains('…'), "masked: {said:?}");
    assert!(!format!("{set:?}").contains(secret), "the header never reaches the transcript");
    let file = std::fs::read_to_string(env.home().join("config.toml")).unwrap();
    assert!(file.contains(secret), "the file holds the value as written: {file}");

    // a plain value is echoed as is
    let plain = save_setting(&mut front, "context.compact_at", "0.5").await;
    assert!(is_set(&findings(&plain)[0], "0.5", "user"), "{plain:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn config_finds_every_merged_leaf_and_enter_writes_the_key_keeping_comments() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("workflow.toml"),
        "# my settings\nversion = 2\n[budget]\n# when to stop\nsession_usd = 6.0  # dollars per session\n",
    )
    .unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let opened = open_setting(&mut front, BUDGET).await;
    let row = setting_row(screen(&opened), BUDGET);
    assert!(row_shows(row, "$6.00"), "{row:?}");
    assert_eq!(row.control.as_ref().map(|c| c.current), Some(None), "6 is not a stop: the value is custom");
    assert!(row.changed, "the file differs from the default");
    for key in [
        "workflow.roles.worker", "workflow.routing.worker_min_confidence", "workflow.gate.pass", "workflow.review.when",
        "workflow.checks.typecheck", "workflow.git.push", "workflow.waves.enabled", "workflow.mcp",
    ] {
        let found = open_setting(&mut front, key).await;
        assert!(has(screen(&found), key), "the merged key {key} is found: {found:?}");
    }
    let opened = open_setting(&mut front, BUDGET).await;

    // edit: the global file sets the key, so it is written there
    let events = save_setting_in(&mut front, &opened, BUDGET, "2.5").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let said = findings(&events);
    assert!(is_set(&said[0], "2.5", "user"), "{said:?}");
    assert!(said.contains(&"applies next session".to_string()), "{said:?}");
    assert!(!said.contains(&"applies now".to_string()), "{said:?}");
    assert!(!said.iter().any(|l| l.contains("next start")), "{said:?}");
    let menu = screen(&events);
    let row = setting_row(menu, BUDGET);
    assert!(row_shows(row, "$2.50"), "the screen is drawn again: {row:?}");
    assert_eq!(selected_of(menu).as_deref(), Some(row.key.as_str()));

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
    let opened = open_setting(&mut front, BUDGET).await;

    // a value the key does not accept is refused and nothing is written
    let bad = save_setting_in(&mut front, &opened, BUDGET, "plenty").await;
    assert!(!errors(&bad).is_empty(), "{bad:?}");
    assert!(!env.home().join("workflow.toml").exists());
    assert!(menu_event(&bad, SETTINGS_MENU).is_some(), "the screen stays");

    // ctrl+g: the next edit goes to the project's file
    let key = setting_row(screen(&opened), BUDGET).key.clone();
    let toggled = menu_action(&mut front, SETTINGS_MENU, Some(key.as_str()), "ctrl+g", None).await;
    let menu = screen(&toggled);
    assert_eq!(scope_label(menu), "saved for this project");
    assert_eq!(selected_of(menu).as_deref(), Some(key.as_str()), "the row stays");
    let edited = save_setting_in(&mut front, &toggled, BUDGET, "1.5").await;
    assert!(errors(&edited).is_empty(), "{edited:?}");
    assert!(is_set(&findings(&edited)[0], "1.5", "project"), "{edited:?}");
    let project_file = std::fs::read_to_string(env.root.join(".teff/workflow.toml")).unwrap();
    assert!(project_file.contains("session_usd = 1.5"), "{project_file}");
    assert!(!env.home().join("workflow.toml").exists(), "the global file was not touched");
    assert!(row_shows(setting_row(screen(&edited), BUDGET), "$1.50"));

    // ctrl+g again: back to the user file
    let flipped = menu_action(&mut front, SETTINGS_MENU, Some(key.as_str()), "ctrl+g", None).await;
    assert_eq!(scope_label(screen(&flipped)), "saved for you");
    let again = save_setting_in(&mut front, &flipped, BUDGET, "2.5").await;
    assert!(is_set(&findings(&again)[0], "2.5", "user"), "{again:?}");
    assert!(env.home().join("workflow.toml").exists());

    // a key of the approved surface written to the project file says approval is coming
    let tests = open_setting(&mut front, "workflow.checks.test_at_end").await;
    let tests_key = setting_row(screen(&tests), "workflow.checks.test_at_end").key.clone();
    let pinned = menu_action(&mut front, SETTINGS_MENU, Some(tests_key.as_str()), "ctrl+g", None).await;
    assert_eq!(scope_label(screen(&pinned)), "saved for this project");
    let hooky = save_setting_in(&mut front, &pinned, "workflow.checks.test_at_end", "full").await;
    assert!(
        findings(&hooky).iter().any(|l| l.contains("approval will be asked at next start")),
        "{hooky:?}"
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn typing_filters_the_loaded_list_without_reading_the_files_again() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    let file = env.home().join("workflow.toml");
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 6.0\n").unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = open_setting(&mut front, BUDGET).await;
    assert!(row_shows(setting_row(screen(&opened), BUDGET), "$6.00"));

    // the file changes behind the screen: a key press that only filters does not see it
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 9.0\n").unwrap();
    let mut query = String::new();
    let mut last = Vec::new();
    for c in "budget".chars() {
        query.push(c);
        last = search(&mut front, &query).await;
        assert!(row_shows(setting_row(screen(&last), BUDGET), "$6.00"), "the list was loaded once: {query}");
    }

    // a write loads the layers again, and so does a fresh open
    let set = save_setting_in(&mut front, &last, BUDGET, "2.5").await;
    assert!(row_shows(setting_row(screen(&set), BUDGET), "$2.50"));
    std::fs::write(&file, "version = 2\n[budget]\nsession_usd = 7.0\n").unwrap();
    let reopened = command(&mut front, "config", BUDGET).await;
    assert!(row_shows(setting_row(screen(&reopened), BUDGET), "$7.00"));
    finish(front, handle).await;
}
