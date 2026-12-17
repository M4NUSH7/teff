//! `/workflow` and `/workflow-global`: rows, scalar edits, role lists from reachable models,
//! key order, the empty-role hint and the trusted-surface note.

use crate::commands_common;

use std::sync::Arc;

use commands_common::*;
use serde_json::{Value, json};
use teff_core::commands::confirm;
use teff_core::models::ModelChoice;
use teff_core::protocol::{Event, FrontEnd};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_core::workflow::reachable;
use teff_provider::fallback::ModelKey;
use teff_provider::probe::{CAPABILITIES_FILE, CapabilityFile, CapabilityRecord};
use teff_provider::WireFormat;

fn session(env: &Env) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    })
}

/// Reads a `workflow.toml` (what the editor writes since 20/01) or a legacy `workflow.json`.
fn read(path: &std::path::Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap();
    if path.extension().is_some_and(|e| e == "toml") {
        return serde_json::to_value(toml::from_str::<toml::Table>(&text).unwrap()).unwrap();
    }
    serde_json::from_str(&text).unwrap()
}

fn project_file(env: &Env) -> std::path::PathBuf {
    env.root.join(".teff").join("workflow.toml")
}

fn legacy_project_file(env: &Env) -> std::path::PathBuf {
    env.root.join(".teff").join("workflow.json")
}

fn cells(events: &[Event], menu: &str, key: &str) -> Vec<String> {
    menu_rows(menu_event(events, menu).unwrap_or_else(|| panic!("no {menu} menu in {events:?}")))
        .into_iter()
        .find(|r| r.0 == key)
        .unwrap_or_else(|| panic!("no row {key}"))
        .1
}

#[tokio::test]
async fn the_menu_has_one_row_per_workflow_key_and_edits_a_scalar_into_the_project_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "workflow", "roles").await;
    let menu = menu_event(&opened, "workflow").expect("the menu");
    let keys: Vec<String> = menu_rows(menu).into_iter().map(|r| r.0).collect();
    for want in [
        "workflow.roles.worker", "workflow.roles.default", "workflow.effort.worker", "workflow.routing.worker_min_confidence",
        "workflow.gate.pass", "workflow.review.when", "workflow.checks.typecheck",
        "workflow.git.push", "workflow.budget.session_usd", "workflow.mcp",
    ] {
        assert!(keys.iter().any(|k| k == want), "{want} in {keys:?}");
    }
    assert!(!keys.iter().any(|k| k == "workflow.version" || k.starts_with("workflow.hooks") || k.starts_with("workflow.cache")));
    let pass = setting_row(menu, "workflow.gate.pass");
    assert_eq!(pass.cells[1], "85%", "the value in words");
    assert!(pass.control.is_some(), "a control, not a range: {pass:?}");
    assert!(pass.help.as_deref().is_some_and(|h| h.ends_with("workflow.gate.pass")), "the help line ends with the key: {pass:?}");

    assert!(!project_file(&env).exists());
    let bad = menu_action(&mut front, "workflow", Some("workflow.gate.pass"), "e", Some("1.5")).await;
    assert!(errors(&bad).iter().any(|e| e.contains("workflow.gate.pass")), "{bad:?}");
    assert!(!project_file(&env).exists(), "a refused value writes nothing");

    let ok = menu_action(&mut front, "workflow", Some("workflow.gate.pass"), "e", Some("0.9")).await;
    assert!(errors(&ok).is_empty(), "{ok:?}");
    assert!(findings(&ok).contains(&"applies next session".to_string()), "gate.pass is read at start");
    assert!(!findings(&ok).contains(&"applies now".to_string()));
    let want = format!("{} is now 90%, for this project", confirm::label("workflow.gate.pass"));
    assert!(findings(&ok).iter().any(|l| l.starts_with(&want)), "{want} in {ok:?}");
    assert!(!findings(&ok).iter().any(|l| l.contains(".teff") || l.contains("workflow.toml") || l.contains(" = ")), "{ok:?}");
    assert_eq!(read(&project_file(&env))["gate"]["pass"], json!(0.9), "created on first write");
    assert_eq!(cells(&ok, "workflow", "workflow.gate.pass")[1], "90%");
    assert!(!env.home().join("workflow.toml").exists(), "the global file is untouched");
    finish(front, handle).await;
}

#[tokio::test]
async fn workflow_global_writes_the_global_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "workflow-global", "").await;
    assert!(menu_event(&opened, "workflow-global").is_some());
    let ok = menu_action(&mut front, "workflow-global", Some("workflow.effort.worker"), "e", Some("medium")).await;
    assert!(errors(&ok).is_empty(), "{ok:?}");
    assert_eq!(read(&env.home().join("workflow.toml"))["effort"]["worker"], "medium");
    assert!(!project_file(&env).exists());
    finish(front, handle).await;
}

#[tokio::test]
async fn an_empty_role_shows_the_hint_and_add_offers_only_reachable_models() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    let list = menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let Event::Menu { footer, rows, .. } = menu_event(&list, "workflow.role").expect("the role list") else { unreachable!() };
    assert!(rows.is_empty());
    assert_eq!(footer.as_deref(), Some("no model is set for the worker role and no default model; set one with /model default"));

    let add = menu_action(&mut front, "workflow.role", None, "a", None).await;
    let offered: Vec<String> = menu_rows(menu_event(&add, "workflow.add").unwrap()).into_iter().map(|r| r.0).collect();
    assert_eq!(offered, ["scripted/scripted-1"], "the keyless provider is not offered");

    let added = menu_action(&mut front, "workflow.add", Some("scripted/scripted-1"), "enter", None).await;
    assert!(errors(&added).is_empty(), "{added:?}");
    assert_eq!(read(&project_file(&env))["agents"]["worker"]["models"], json!(["scripted/scripted-1"]));
    let rows = menu_rows(menu_event(&added, "workflow.role").expect("back to the list"));
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["scripted/scripted-1"]);

    let again = menu_action(&mut front, "workflow.role", None, "a", None).await;
    let Event::Menu { rows, footer, .. } = menu_event(&again, "workflow.add").unwrap() else { unreachable!() };
    assert!(rows.is_empty() && footer.is_some(), "a model already in the list is not offered again");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_model_the_capability_file_says_cannot_call_tools_is_not_offered() {
    let env = Env::new();
    let mut caps = CapabilityFile::default();
    let record = CapabilityRecord {
        checked_at: 1,
        streaming: true,
        tool_calls: false,
        decisions: None,
        parallel_tool_calls: None,
        usage_fields: vec![],
        format: WireFormat::ChatCompletions,
        error: None,
    };
    caps.insert("scripted", "scripted-1", record);
    std::fs::create_dir_all(env.home().join("cache")).unwrap();
    caps.save(&env.home().join("cache").join(CAPABILITIES_FILE)).unwrap();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let add = menu_action(&mut front, "workflow.role", None, "a", None).await;
    assert!(menu_rows(menu_event(&add, "workflow.add").unwrap()).is_empty());
    finish(front, handle).await;
}

#[tokio::test]
async fn roles_move_and_remove_and_the_file_keeps_its_key_order() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        legacy_project_file(&env),
        r#"{"version":1,"gate":{"pass":0.9},"roles":{"worker":["a/x","b/y","c/z"],"reviewer":["d/w"]},"effort":{"worker":"low"}}"#,
    )
    .unwrap();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let worker = |env: &Env| read(&legacy_project_file(env))["roles"]["worker"].clone();

    menu_action(&mut front, "workflow.role", Some("a/x"), "j", None).await;
    assert_eq!(worker(&env), json!(["b/y", "a/x", "c/z"]));
    menu_action(&mut front, "workflow.role", Some("c/z"), "u", None).await;
    assert_eq!(worker(&env), json!(["b/y", "c/z", "a/x"]));
    let edge = menu_action(&mut front, "workflow.role", Some("b/y"), "u", None).await;
    assert_eq!(worker(&env), json!(["b/y", "c/z", "a/x"]), "the first cannot move up");
    assert!(errors(&edge).is_empty());
    menu_action(&mut front, "workflow.role", Some("c/z"), "d", None).await;
    assert_eq!(worker(&env), json!(["b/y", "a/x"]));

    let text = std::fs::read_to_string(legacy_project_file(&env)).unwrap();
    let order: Vec<usize> = ["\"version\"", "\"gate\"", "\"roles\"", "\"effort\""].iter().map(|k| text.find(k).unwrap()).collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "top-level order kept: {text}");
    let roles: Vec<usize> = ["\"worker\"", "\"reviewer\""].iter().map(|k| text.find(k).unwrap()).collect();
    assert!(roles[0] < roles[1], "role order kept: {text}");

    let back = menu_action(&mut front, "workflow.role", None, "esc", None).await;
    let Event::Menu { selected, .. } = menu_event(&back, "workflow").expect("back to the main menu") else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("workflow.roles.worker"));
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_without_a_list_says_where_it_takes_its_models_from() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.json"), r#"{"roles":{"default":["a/x"]}}"#).unwrap();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    let list = menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    let Event::Menu { footer, .. } = menu_event(&list, "workflow.role").unwrap() else { unreachable!() };
    assert_eq!(footer.as_deref(), Some("empty: uses a/x"));
    finish(front, handle).await;
}

#[tokio::test]
async fn project_edits_of_checks_and_mcp_say_the_next_start_asks_for_approval() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    let note = confirm::TRUSTED_NOTE;
    let checks = menu_action(&mut front, "workflow", Some("workflow.checks.test"), "e", Some("cargo test")).await;
    assert!(findings(&checks).iter().any(|l| l == note), "{checks:?}");
    let plain = menu_action(&mut front, "workflow", Some("workflow.gate.fill"), "e", Some("0.7")).await;
    assert!(!findings(&plain).iter().any(|l| l.contains(note)), "{plain:?}");
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "workflow-global", "").await;
    let global = menu_action(&mut front, "workflow-global", Some("workflow.checks.test"), "e", Some("cargo test")).await;
    assert!(!findings(&global).iter().any(|l| l.contains(note)), "the global file is not a project surface: {global:?}");
    finish(front, handle).await;
}

fn choice(provider: &str, model: &str, has_key: bool, tools: bool) -> ModelChoice {
    ModelChoice {
        image_input: false,
        key: ModelKey { provider: provider.into(), model: model.into() },
        variant: None,
        context: 1000,
        tools,
        reasoning: false,
        price: None,
        has_key,
    }
}

fn record(tool_calls: bool, error: Option<&str>, streaming: bool) -> CapabilityRecord {
    CapabilityRecord {
        checked_at: 1,
        streaming,
        tool_calls,
        decisions: None,
        parallel_tool_calls: None,
        usage_fields: vec![],
        format: WireFormat::ChatCompletions,
        error: error.map(String::from),
    }
}

#[test]
fn reachable_needs_a_key_or_a_local_provider_and_tool_calls_where_probed() {
    let choices = vec![
        choice("keyed", "plain", true, true),
        choice("keyless", "m", false, true),
        choice("keyed", "no-tools", true, true),
        choice("keyed", "tools", true, false),
        choice("keyed", "unfinished", true, true),
        choice("local", "model", true, true),
    ];
    let mut caps = CapabilityFile::default();
    caps.insert("keyed", "no-tools", record(false, None, true));
    caps.insert("keyed", "tools", record(true, None, true));
    caps.insert("keyed", "unfinished", record(false, Some("timeout"), false));
    assert_eq!(reachable(&choices, &caps), ["keyed/plain", "keyed/tools", "keyed/unfinished", "local/model"]);
}
