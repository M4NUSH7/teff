//! `/model`: text forms, the screen, session overrides and the files it writes.

use crate::commands_common;

use std::sync::Arc;

use commands_common::*;
use serde_json::json;
use teff_core::models::Models;
use teff_core::protocol::{Event, Role};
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
    command(&mut front, "model", "worker").await;
    menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    menu_action(&mut front, "models.pick", Some("scripted/scripted-1"), "enter", None).await;
    let saved = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let said = findings(&saved);
    assert_eq!(said[0], "Set Worker model to scripted/scripted-1 (saved to user)");
    assert_eq!(said[1], "The project file also sets Worker and still wins", "{said:?}");

    // no project value: no second sentence
    command(&mut front, "model", "reviewer").await;
    menu_action(&mut front, "models", Some("reviewer"), "enter", None).await;
    menu_action(&mut front, "models.pick", Some("scripted/scripted-1"), "enter", None).await;
    let saved = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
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
async fn model_opens_a_menu_of_the_choices_for_the_orchestrator() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    // no argument: the screen; a role: the screen on that row
    let opened = command(&mut front, "model", "").await;
    assert!(menu_event(&opened, "models").is_some(), "{opened:?}");
    let worker = command(&mut front, "model", "worker").await;
    let Event::Menu { selected, .. } = menu_event(&worker, "models").unwrap() else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("worker"));
    let default = command(&mut front, "model", "default").await;
    let Event::Menu { selected, .. } = menu_event(&default, "models").unwrap() else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("main"));

    // Enter on a role: the picker of every choice
    let picker = menu_action(&mut front, "models", Some("orchestrator"), "enter", None).await;
    let menu = menu_event(&picker, "models.pick").expect("the orchestrator's picker");
    let Event::Menu { columns, rows, keys, .. } = menu else { unreachable!() };
    assert_eq!(columns, &["model", "variant", "ctx", "tools", "img", "effort", "price"]);
    let free = rows.iter().find(|r| r.key == "other/free-model:free").unwrap();
    assert_eq!(free.cells, ["other/free-model:free", "free", "131k", "yes", "-", "-", "free"]);
    assert!(free.dim, "no key for its provider");
    let paid = rows.iter().find(|r| r.key == "scripted/scripted-1").unwrap();
    assert_eq!(paid.cells, ["scripted/scripted-1", "-", "200k", "yes", "yes", "med", "$3/$15"]);
    assert!(!paid.dim);
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["enter", "esc"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn model_menu_enter_picks_for_the_session_and_f_cycles_the_effort() {
    // Enter now saves (after the scope); s picks for the session; f cycles that pick's effort
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "model", "worker").await;

    menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    menu_action(&mut front, "models.pick", Some("other/free-model:free"), "enter", None).await;
    let saved = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
    assert_eq!(findings(&saved)[0], "Set Worker model to other/free-model:free (saved to user)");
    assert!(saved.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "models.scope")));
    assert_eq!(models.current(Role::Worker), None, "a save is not a session pick");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    // s then f on a model without reasoning is refused
    menu_action(&mut front, "models", Some("worker"), "s", None).await;
    let picked = menu_action(&mut front, "models.pick", Some("other/free-model:free"), "enter", None).await;
    assert_eq!(findings(&picked), ["Set Worker model to other/free-model:free (this session only)"]);
    assert!(picked.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "models.pick")));
    assert_eq!(models.current(Role::Worker), Some(free_key()));
    let refused = menu_action(&mut front, "models", Some("worker"), "f", None).await;
    assert!(errors(&refused)[0].contains("takes no effort level"), "{refused:?}");

    // f cycles medium -> high -> low, applies it with the model and redraws the screen
    menu_action(&mut front, "models", Some("worker"), "s", None).await;
    menu_action(&mut front, "models.pick", Some("scripted/scripted-1"), "enter", None).await;
    let high = menu_action(&mut front, "models", Some("worker"), "f", None).await;
    assert_eq!(models.effort(Role::Worker), Some(Effort::High));
    assert_eq!(models.current(Role::Worker), Some(StaticModels::key()));
    let menu = menu_event(&high, "models").expect("redrawn");
    let row = menu_rows(menu).into_iter().find(|r| r.0 == "worker").unwrap();
    assert_eq!(row.1[1], "scripted/scripted-1 · high");
    menu_action(&mut front, "models", Some("worker"), "f", None).await;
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

    command(&mut front, "model", "worker").await;
    menu_action(&mut front, "models", Some("worker"), "s", None).await;
    let session = menu_action(&mut front, "models.pick", Some("other/free-model:free"), "enter", None).await;
    assert!(errors(&session).is_empty(), "{session:?}");
    assert!(!env.home().join("workflow.toml").exists(), "s writes no file");
    assert_eq!(*models.reloads.lock().unwrap(), 0);

    menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    menu_action(&mut front, "models.pick", Some("other/free-model:free"), "enter", None).await;
    let saved = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let said = findings(&saved);
    assert_eq!(said[0], "Set Worker model to other/free-model:free (saved to user)");
    assert!(said.contains(&"applies now".to_string()), "{said:?}");
    assert_eq!(*models.reloads.lock().unwrap(), 1, "the session reloaded its models");
    assert_eq!(models.current(Role::Worker), None, "the saved model replaces the session pick");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));

    command(&mut front, "model", "default").await;
    menu_action(&mut front, "models", Some("main"), "enter", None).await;
    menu_action(&mut front, "models.pick", Some("scripted/scripted-1"), "enter", None).await;
    let saved = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let file = workflow_file(&env.home().join("workflow.toml"));
    assert_eq!(file["agents"]["default"]["models"], json!(["scripted/scripted-1"]));
    assert_eq!(file["agents"]["worker"]["models"], json!(["other/free-model:free"]));
    // the screen shows the saved default
    let reopened = command(&mut front, "model", "default").await;
    let main = menu_rows(menu_event(&reopened, "models").unwrap()).into_iter().find(|r| r.0 == "main").unwrap();
    assert_eq!(main.1, ["Main", "scripted/scripted-1", "user"]);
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
    let worker = menu_rows(menu_event(&opened, "models").unwrap()).into_iter().find(|r| r.0 == "worker").unwrap();
    assert_eq!(worker.1, ["Worker", "inherits Main", "-"], "no override in the new session");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_list_prints_what_each_role_uses_and_what_the_files_set() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    command(&mut front, "model", "worker scripted/scripted-1").await;
    let groups = grouped(&command(&mut front, "model", "list").await);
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
