//! `/agent-config`: each role, what it inherits, and the writes it makes.

use crate::commands_common;

use commands_common::*;
use serde_json::json;
use teff_core::commands::confirm::{self, Scope};
use teff_core::protocol::Event;

#[tokio::test]
async fn agent_config_shows_each_role_and_what_it_inherits() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("workflow.json"),
        r#"{"version": 1, "roles": {"implementor": ["a/impl"], "default": ["a/base"]}}"#,
    )
    .unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    let opened = command(&mut front, "agent-config", "").await;
    let menu = menu_event(&opened, "agent-config").expect("the menu");
    let Event::Menu { rows, keys, .. } = menu else { unreachable!() };
    let names: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(names, ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"]);
    let cell = |role: &str| rows.iter().find(|r| r.key == role).unwrap().clone();
    assert_eq!(cell("orchestrator").cells[1], "(inherits implementor)");
    assert!(cell("orchestrator").dim);
    assert_eq!(cell("implementor").cells[1], "a/impl");
    assert!(!cell("implementor").dim);
    assert_eq!(cell("worker").cells[1], "(inherits default)");
    assert_eq!(cell("utility").cells[1], "(inherits default)");
    assert_eq!(cell("default").cells[1], "a/base");
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["c", "d", "esc"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn agent_config_customize_writes_the_project_file_and_d_inherits_again() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "agent-config", "").await;

    let scope = menu_action(&mut front, "agent-config", Some("worker"), "c", None).await;
    let options: Vec<String> = menu_rows(menu_event(&scope, "agent-config.scope").expect("the scope picker")).into_iter().map(|r| r.0).collect();
    assert_eq!(options, ["project", "global"]);
    let pick = menu_action(&mut front, "agent-config.scope", Some("project"), "enter", None).await;
    let menu = menu_event(&pick, "agent-config.model").expect("the model picker");
    assert_eq!(menu_rows(menu).len(), 2);
    let done = menu_action(&mut front, "agent-config.model", Some("scripted/scripted-1"), "enter", None).await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert!(findings(&done).contains(&"applies now".to_string()));
    assert!(findings(&done).contains(&confirm::set("Worker model", "scripted/scripted-1", Scope::Project)), "{done:?}");
    assert!(!findings(&done).iter().any(|l| l.contains(".teff") || l.contains("workflow.")), "{done:?}");
    assert_eq!(*models.reloads.lock().unwrap(), 1);
    let project = env.root.join(".teff").join("workflow.toml");
    assert_eq!(workflow_file(&project)["agents"]["worker"]["models"], json!(["scripted/scripted-1"]));
    assert!(!env.home().join("workflow.json").exists(), "the global file is untouched");
    let menu = menu_event(&done, "agent-config").expect("back to the rows");
    let row = menu_rows(menu).into_iter().find(|r| r.0 == "worker").unwrap();
    assert_eq!(row.1[1], "scripted/scripted-1");
    assert_eq!(row.1[2], ".teff/workflow.toml");

    // d clears it in the file that set it
    let cleared = menu_action(&mut front, "agent-config", Some("worker"), "d", None).await;
    assert!(errors(&cleared).is_empty(), "{cleared:?}");
    assert!(findings(&cleared).contains(&confirm::inherits("Worker", "Main", Scope::Project)), "{cleared:?}");
    assert_eq!(workflow_file(&project)["agents"]["worker"]["models"], json!([]));
    let row = menu_rows(menu_event(&cleared, "agent-config").unwrap()).into_iter().find(|r| r.0 == "worker").unwrap();
    assert_eq!(row.1[1], "(inherits default: none)");
    let again = menu_action(&mut front, "agent-config", Some("worker"), "d", None).await;
    assert_eq!(findings(&again), ["Worker already uses the Main model"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn agent_config_role_opens_that_row_and_starts_customize_at_global_scope() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    let opened = command(&mut front, "agent-config-default", "").await;
    let Event::Menu { selected, .. } = menu_event(&opened, "agent-config").expect("the rows") else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("default"));
    assert!(menu_event(&opened, "agent-config.scope").is_some(), "customize started");
    menu_action(&mut front, "agent-config.scope", Some("global"), "enter", None).await;
    let done = menu_action(&mut front, "agent-config.model", Some("other/free-model:free"), "enter", None).await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert!(findings(&done).contains(&confirm::set("Main model", "other/free-model:free", Scope::User)), "{done:?}");
    assert_eq!(workflow_file(&env.home().join("workflow.toml"))["agents"]["default"]["models"], json!(["other/free-model:free"]));

    // esc in the model picker goes back to the rows without writing
    command(&mut front, "agent-config-reviewer", "").await;
    menu_action(&mut front, "agent-config.scope", Some("global"), "enter", None).await;
    let back = menu_action(&mut front, "agent-config.model", Some("scripted/scripted-1"), "esc", None).await;
    let Event::Menu { selected, .. } = menu_event(&back, "agent-config").expect("the rows") else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("reviewer"));
    assert!(workflow_file(&env.home().join("workflow.toml"))["agents"].get("reviewer").is_none());

    for role in ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"] {
        let listed = command(&mut front, "help", &format!("agent-config-{role}")).await;
        assert!(findings(&listed).iter().any(|l| l.starts_with(&format!("/agent-config-{role}  "))), "{role}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn agent_config_d_clears_the_role_in_both_files() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::create_dir_all(env.home()).unwrap();
    let project = env.root.join(".teff").join("workflow.json");
    let global = env.home().join("workflow.json");
    std::fs::write(&project, r#"{"version": 1, "roles": {"worker": ["a/project"]}}"#).unwrap();
    std::fs::write(&global, r#"{"version": 1, "roles": {"worker": ["a/global"], "default": ["a/base"]}}"#).unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "agent-config", "").await;

    let cleared = menu_action(&mut front, "agent-config", Some("worker"), "d", None).await;
    assert!(errors(&cleared).is_empty(), "{cleared:?}");
    let said = findings(&cleared);
    assert!(said.contains(&confirm::inherits("Worker", "Main", Scope::Project)), "{said:?}");
    assert!(said.contains(&confirm::inherits("Worker", "Main", Scope::User)), "{said:?}");
    assert_eq!(workflow_file(&project)["roles"]["worker"], json!([]));
    assert_eq!(workflow_file(&global)["roles"]["worker"], json!([]));
    assert_eq!(workflow_file(&global)["roles"]["default"], json!(["a/base"]));
    let row = menu_rows(menu_event(&cleared, "agent-config").unwrap()).into_iter().find(|r| r.0 == "worker").unwrap();
    assert_eq!(row.1[1], "(inherits default)", "it inherits after one d");
    finish(front, handle).await;
}
