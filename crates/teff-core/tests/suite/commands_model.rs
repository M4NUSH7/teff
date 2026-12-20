//! `/model`: text forms, the screen, session overrides and the files it writes.

use crate::commands_common;

use std::sync::Arc;

use commands_common::*;
use serde_json::json;
use teff_core::models::Models;
use teff_core::protocol::{Event, Role, RowMark};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::Effort;

#[tokio::test]
async fn model_s_says_when_the_project_file_still_sets_the_role() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        env.root.join(".teff").join("workflow.json"),
        r#"{"version": 1, "roles": {"worker": ["a/project"]}}"#,
    )
    .unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let saved = pick_model(&mut front, "worker", "scripted/scripted-1", false, "user").await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let said = findings(&saved);
    assert_eq!(said[0], "Set Worker model to scripted/scripted-1 (saved to user)");
    assert_eq!(said[1], "The project file also sets Worker and still wins", "{said:?}");

    // no project value: no second sentence
    let saved = pick_model(&mut front, "reviewer", "scripted/scripted-1", false, "user").await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    assert!(!findings(&saved).iter().any(|l| l.contains("still wins")), "{saved:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_text_forms_set_and_clear_overrides() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;

    let set = findings(&command(&mut front, "model", "worker openrouter/vendor/some-model").await);
    assert_eq!(set, ["Set Worker model to openrouter/vendor/some-model (this session only)"]);
    assert_eq!(models.current(Role::Worker).unwrap().to_string(), "openrouter/vendor/some-model");

    let cleared = findings(&command(&mut front, "model", "worker -").await);
    assert_eq!(cleared, ["Set Worker to use the Main model (this session only)"]);
    assert_eq!(models.current(Role::Worker), None);

    assert!(errors(&command(&mut front, "model", "boss x/y").await)[0].contains("unknown role `boss`"));
    assert!(errors(&command(&mut front, "model", "boss").await)[0].contains("unknown role `boss`"));
    assert!(errors(&command(&mut front, "model", "worker nonsense").await)[0].contains("is not provider/model"));
    assert!(errors(&command(&mut front, "model", "default x/y").await)[0].contains("/model main"));
    finish(front, handle).await;
}

#[tokio::test]
async fn model_opens_a_list_of_the_choices_for_a_role() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    // no argument: the lead's list; a role: the list of that role, on its tab
    let opened = command(&mut front, "model", "").await;
    assert!(menu_event(&opened, "models").is_some(), "{opened:?}");
    let worker = command(&mut front, "model", "worker").await;
    let Event::Menu { tab, .. } = menu_event(&worker, "models").unwrap() else { unreachable!() };
    assert_eq!(*tab, 1);
    let default = command(&mut front, "model", "default").await;
    let Event::Menu { tab, .. } = menu_event(&default, "models").unwrap() else { unreachable!() };
    assert_eq!(*tab, 0);

    // the planner's list holds every choice, each with its provider, its price and its mark
    let planner = command(&mut front, "model", "orchestrator").await;
    let menu = menu_event(&planner, "models").expect("the planner's list");
    let Event::Menu { rows, keys, .. } = menu else { unreachable!() };
    let free = rows.iter().find(|r| r.key == "other/free-model:free").unwrap();
    assert!(free.dim, "no key for its provider");
    assert_eq!(free.group.as_deref(), Some("other"));
    assert_eq!(free.mark, RowMark::None);
    let paid = rows.iter().find(|r| r.key == "scripted/scripted-1").unwrap();
    assert!(!paid.dim);
    assert_eq!(paid.group.as_deref(), Some("scripted"));
    assert_eq!(paid.mark, RowMark::On, "the planner's model in use");
    assert!(paid.cells.iter().any(|c| c.contains('$')), "a price class: {paid:?}");
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["enter", "ctrl+s", "ctrl+e", "esc"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn model_list_enter_saves_s_picks_for_the_session_and_f_cycles_the_effort() {
    // Enter now saves (after the scope); s picks for the session; f cycles that pick's effort
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;

    let saved = pick_model(&mut front, "worker", "other/free-model:free", false, "user").await;
    assert_eq!(findings(&saved)[0], "Set Worker model to other/free-model:free (saved to user)");
    assert!(saved.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "models.scope")));
    assert_eq!(models.current(Role::Worker), None, "a save is not a session pick");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    // s then f on a model without reasoning is refused
    let picked = pick_model(&mut front, "worker", "other/free-model:free", true, "").await;
    assert_eq!(findings(&picked), ["Set Worker model to other/free-model:free (this session only)"]);
    assert_eq!(models.current(Role::Worker), Some(free_key()));
    let refused = menu_action(&mut front, "models", Some("other/free-model:free"), "f", None).await;
    assert!(errors(&refused)[0].contains("takes no effort level"), "{refused:?}");

    // f cycles medium -> high -> low, applies it with the model and redraws the list
    pick_model(&mut front, "worker", "scripted/scripted-1", true, "").await;
    let high = menu_action(&mut front, "models", Some("scripted/scripted-1"), "f", None).await;
    assert_eq!(models.effort(Role::Worker), Some(Effort::High));
    assert_eq!(models.current(Role::Worker), Some(StaticModels::key()));
    let menu = menu_event(&high, "models").expect("redrawn");
    let Event::Menu { rows, .. } = menu else { unreachable!() };
    let on = rows.iter().find(|r| r.key == "scripted/scripted-1").unwrap();
    assert!(format!("{on:?}").contains("high"), "the effort shows on the model's row: {on:?}");
    menu_action(&mut front, "models", Some("scripted/scripted-1"), "f", None).await;
    assert_eq!(models.effort(Role::Worker), Some(Effort::Low));
    finish(front, handle).await;
}

#[tokio::test]
async fn model_menu_s_saves_the_role_or_the_default_in_the_global_workflow_and_reloads() {
    // s is session only now; Enter and a scope save and reload
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "model", "worker x/y").await;

    let session = pick_model(&mut front, "worker", "other/free-model:free", true, "").await;
    assert!(errors(&session).is_empty(), "{session:?}");
    assert!(!env.home().join("workflow.toml").exists(), "s writes no file");
    assert_eq!(*models.reloads.lock().unwrap(), 0);

    let saved = pick_model(&mut front, "worker", "other/free-model:free", false, "user").await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let said = findings(&saved);
    assert_eq!(said[0], "Set Worker model to other/free-model:free (saved to user)");
    assert!(said.contains(&"applies now".to_string()), "{said:?}");
    assert_eq!(*models.reloads.lock().unwrap(), 1, "the session reloaded its models");
    assert_eq!(models.current(Role::Worker), None, "the saved model replaces the session pick");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    let saved = pick_model(&mut front, "default", "scripted/scripted-1", false, "user").await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["default"]["models"], json!(["scripted/scripted-1"]));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));
    // the lead's list marks the saved default
    let reopened = command(&mut front, "model", "default").await;
    assert_eq!(marked_row(&reopened, "models").as_deref(), Some("scripted/scripted-1"));
    finish(front, handle).await;
}

#[tokio::test]
async fn a_model_override_does_not_reach_a_new_session_object() {
    // the override lives in the session's `Models`; another session starts clean
    let env = Env::new();
    let make = |env: &Env| {
        engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |b| {
            b.models(Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))))));
        })
    };
    let (mut front, handle) = make(&env);
    start(&mut front).await;
    command(&mut front, "model", "worker x/y").await;
    finish(front, handle).await;

    let (mut front, handle) = make(&env);
    start(&mut front).await;
    let opened = command(&mut front, "model", "worker").await;
    assert_eq!(selected_row(&opened, "models").as_deref(), Some("-"), "no override in the new session: the worker follows the lead");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_list_prints_what_each_role_uses_and_what_the_files_set() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    command(&mut front, "model", "worker scripted/scripted-1").await;
    let groups = grouped_by(&command(&mut front, "model", "list").await, |l| ["this session", "configured"].contains(&l));
    let titles: Vec<&str> = groups.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(titles, ["this session", "configured"]);
    let roles = |lines: &[String]| -> Vec<String> {
        lines.iter().map(|l| l.split("  ").next().unwrap().to_string()).collect()
    };
    assert_eq!(roles(&groups[0].1), ["orchestrator", "implementor", "worker", "reviewer", "utility", "Decision"]);
    assert_eq!(
        roles(&groups[1].1),
        ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"]
    );
    assert!(groups[1].1.iter().all(|l| l.contains("(inherits") || l.contains("(none)")), "{groups:?}");
    finish(front, handle).await;
}
