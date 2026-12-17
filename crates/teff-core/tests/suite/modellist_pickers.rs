//! The pickers show the models `modellist.toml` allows; the lookups and typed ids still see
//! every model.

use crate::commands_common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;

use commands_common::*;
use teff_core::config;
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::Event;
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_provider::catalogue::embedded;
use teff_provider::model_list::{self, ListFile};
use teff_provider::{ProviderSettings, Registry, Secret, WireFormat};

const LOCAL: &str = "http://127.0.0.1:1/v1";
const LISTED: [&str; 4] = ["a-one", "a-two", "b-three", "c-four"];

fn provider_section() -> String {
    format!("[providers.fa]\nbase_url = \"{LOCAL}\"\nformat = \"chat_completions\"\n")
}

fn user_file(env: &Env) -> std::path::PathBuf {
    env.home().join("modellist.toml")
}

fn project_file(env: &Env) -> std::path::PathBuf {
    env.root.join(".teff").join("modellist.toml")
}

/// A home whose config has the custom provider `fa` and whose cache lists four models for it.
fn prepare_home(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), provider_section()).unwrap();
    let file = ListFile { fetched_at: 1, models: LISTED.iter().map(|m| m.to_string()).collect() };
    model_list::write(&env.home().join("cache"), "fa", &file).unwrap();
}

/// `RoleModels` over a registry built from the same list, with the picker filter on both files.
fn role_models(env: &Env) -> RoleModels {
    prepare_home(env);
    let settings = Arc::new(config::load(&env.teff_home(), &env.project(), &env.library()).unwrap());
    let provider_settings = BTreeMap::from([(
        "fa".to_string(),
        ProviderSettings {
            base_url: Some(LOCAL.into()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        },
    )]);
    let lists = BTreeMap::from([("fa".to_string(), LISTED.iter().map(|m| m.to_string()).collect())]);
    let registry = Registry::from_catalogue_with(embedded(), &provider_settings, &lists).unwrap();
    RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("exhausted.json"),
        Arc::new(|_, _, _| unreachable!("no call is made")),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
    .with_modellist(user_file(env), project_file(env))
}

fn fa(models: &[teff_core::models::ModelChoice]) -> Vec<String> {
    models
        .iter()
        .filter(|c| c.key.provider == "fa")
        .map(|c| c.key.model.clone())
        .collect()
}

#[test]
fn picker_choices_filters_and_orders_while_choices_does_not() {
    let env = Env::new();
    let models = role_models(&env);
    assert_eq!(fa(&models.picker_choices()), LISTED, "no file: every model");

    std::fs::write(
        user_file(&env),
        "[providers.fa]\nmodels = [\"a-*\"]\nactive = [\"c-four\", \"a-two\"]\n",
    )
    .unwrap();
    assert_eq!(fa(&models.picker_choices()), ["c-four", "a-two", "a-one"], "active first, b-three filtered");
    assert_eq!(fa(&models.choices()), LISTED, "choices() is unchanged");

    // The file is read on every call: the next picker open sees the edit.
    std::fs::write(user_file(&env), "[providers.fa]\nmodels = [\"b-*\"]\n").unwrap();
    assert_eq!(fa(&models.picker_choices()), ["b-three"]);
    // The project table replaces the user table for the provider.
    std::fs::create_dir_all(project_file(&env).parent().unwrap()).unwrap();
    std::fs::write(project_file(&env), "[providers.fa]\nmodels = [\"c-*\"]\n").unwrap();
    assert_eq!(fa(&models.picker_choices()), ["c-four"]);
}

#[test]
fn a_file_that_does_not_parse_shows_every_model_and_gives_one_notice() {
    let env = Env::new();
    let models = role_models(&env);
    std::fs::write(user_file(&env), "[providers.fa\n").unwrap();
    assert_eq!(fa(&models.picker_choices()), LISTED);
    assert_eq!(fa(&models.picker_choices()), LISTED);
    let notices = models.take_picker_notices();
    assert_eq!(notices.len(), 1, "once, however often the picker opens: {notices:?}");
    assert!(notices[0].contains("modellist.toml"), "{notices:?}");
    assert!(models.take_picker_notices().is_empty());
}

#[test]
fn an_empty_models_list_shows_nothing_in_the_pickers() {
    let env = Env::new();
    let models = role_models(&env);
    std::fs::write(user_file(&env), "[providers.fa]\nmodels = []\n").unwrap();
    assert!(fa(&models.picker_choices()).is_empty());
    assert!(models.take_picker_notices().is_empty());
}

/// The three pickers and the typed forms, through a session wired as `teff` wires it (the
/// models come from `modellist::install`, not from the test).
#[tokio::test]
async fn the_model_workflow_and_config_pickers_omit_a_disallowed_model_but_a_typed_id_is_accepted() {
    let env = Env::new();
    prepare_home(&env);
    std::fs::write(user_file(&env), "[providers.fa]\nmodels = [\"a-*\"]\nactive = [\"a-two\"]\n").unwrap();
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let options = SessionOptions { approvals: Approvals::Interactive, ..Default::default() };
    let (mut front, handle) = open(prepared, options).unwrap();
    start(&mut front).await;

    let rows_of = |events: &[Event], menu: &str| -> Vec<String> {
        menu_rows(menu_event(events, menu).unwrap_or_else(|| panic!("no {menu}: {events:?}")))
            .into_iter()
            .map(|r| r.0)
            .filter(|k| k.starts_with("fa/"))
            .collect()
    };

    // /model
    let opened = command(&mut front, "model", "worker").await;
    assert_eq!(rows_of(&opened, "models"), ["fa/a-two", "fa/a-one"], "active first, b and c omitted");

    // /workflow: the add list of a role
    command(&mut front, "workflow", "roles").await;
    menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let add = menu_action(&mut front, "workflow.role", None, "a", None).await;
    assert_eq!(rows_of(&add, "workflow.add"), ["fa/a-two", "fa/a-one"]);

    // /config: the model picker of a role key
    let found = open_setting(&mut front, "workflow.roles.worker").await;
    let row = setting_row(menu_event(&found, SETTINGS_MENU).expect("the search"), "workflow.roles.worker");
    let picker = menu_action(&mut front, SETTINGS_MENU, Some(row.key.as_str()), "enter", None).await;
    assert_eq!(rows_of(&picker, "config.pick"), ["fa/a-two", "fa/a-one"]);

    // A typed id the file does not allow is still accepted, by /model and as a role entry.
    let typed = command(&mut front, "model", "worker fa/c-four").await;
    assert!(errors(&typed).is_empty(), "{typed:?}");
    assert_eq!(findings(&typed), ["Set Worker model to fa/c-four (this session only)"]);
    let set = save_setting_in(&mut front, &found, "workflow.roles.worker", "fa/b-three").await;
    assert!(errors(&set).is_empty(), "{set:?}");

    // The file is read again at the next open.
    std::fs::write(user_file(&env), "[providers.fa]\nmodels = [\"c-*\"]\n").unwrap();
    let again = command(&mut front, "model", "worker").await;
    assert_eq!(rows_of(&again, "models"), ["fa/c-four"]);
    finish(front, handle).await;
}

/// A session over a `modellist.toml` that does not parse.
async fn broken_list_session(env: &Env) -> (teff_core::protocol::FrontEnd, teff_core::session::SessionHandle) {
    prepare_home(env);
    std::fs::write(user_file(env), "[providers.fa\n").unwrap();
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let options = SessionOptions { approvals: Approvals::Interactive, ..Default::default() };
    let (mut front, handle) = open(prepared, options).unwrap();
    start(&mut front).await;
    (front, handle)
}

fn parse_notices(events: &[Event]) -> Vec<String> {
    findings(events).into_iter().filter(|l| l.contains("modellist.toml did not parse")).collect()
}

/// Every picker tells the user once that `modellist.toml` was ignored.
#[tokio::test]
async fn the_pickers_show_the_modellist_parse_notice_once() {
    let env = Env::new();
    let (mut front, handle) = broken_list_session(&env).await;
    let first = command(&mut front, "model", "worker").await;
    assert_eq!(parse_notices(&first).len(), 1, "/model: {first:?}");
    let again = command(&mut front, "model", "worker").await;
    assert!(parse_notices(&again).is_empty(), "once per session: {again:?}");
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = broken_list_session(&env).await;
    command(&mut front, "workflow", "roles").await;
    menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let add = menu_action(&mut front, "workflow.role", None, "a", None).await;
    assert_eq!(parse_notices(&add).len(), 1, "/workflow add: {add:?}");
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = broken_list_session(&env).await;
    let found = open_setting(&mut front, "workflow.roles.worker").await;
    let row = setting_row(menu_event(&found, SETTINGS_MENU).expect("the search"), "workflow.roles.worker");
    let pick = menu_action(&mut front, SETTINGS_MENU, Some(row.key.as_str()), "enter", None).await;
    assert_eq!(parse_notices(&found).len() + parse_notices(&pick).len(), 1, "/settings pick: {pick:?}");
    finish(front, handle).await;
}
