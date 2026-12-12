//! 46-04b: `none` is an effort a role can be set to, the kernel asks for the effort of a stage and raises it one step.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use commands_common::{Env, OverrideModels, command, errors, finish, menu_action, menu_event, menu_rows, override_session, start};
use serde_json::json;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow, rules};
use teff_core::kernel::stage_effort::{for_stage, raise, role_of};
use teff_core::kernel::types::Stage;
use teff_core::models::{AgentModels, Models, RoleModels};
use teff_core::protocol::Role;
use teff_core::providers::registry;
use teff_core::testing::{ScriptedProvider, StaticModels};
use teff_provider::{Effort, Provider, Secret};

/// The production models over a workflow file given as JSON; no provider is needed to read an effort.
fn role_models(workflow: serde_json::Value) -> RoleModels {
    let workflow: Workflow = serde_json::from_value(workflow).unwrap();
    let settings = Arc::new(Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    RoleModels::from_parts(
        settings,
        registry,
        PathBuf::from("46-04b-unused.json"),
        Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
}

/// `/model worker` with a session pick of the one model that takes an effort, so `f` has a row to cycle.
async fn worker_on_scripted(front: &mut teff_core::protocol::FrontEnd) {
    command(front, "model", "worker").await;
    menu_action(front, "models", Some("worker"), "s", None).await;
    menu_action(front, "models.pick", Some("scripted/scripted-1"), "enter", None).await;
}

#[test]
fn effort_rule_accepts_none() {
    assert!(rules::check("workflow.effort.worker", &json!("none")).is_ok());
    assert!(rules::check("workflow.effort.worker", &json!("max")).is_err());
}

#[test]
fn parse_and_settings_effort_none() {
    assert_eq!(AgentModels::parse_effort("none"), Some(Effort::None));
    let models = role_models(json!({"version": 1, "effort": {"worker": "none"}}));
    assert_eq!(models.effort(Role::Worker), Some(Effort::None));
}

#[tokio::test]
async fn effort_cell_shows_none() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    worker_on_scripted(&mut front).await;
    models.set_effort(Role::Worker, Some(Effort::None)).unwrap();
    let opened = command(&mut front, "model", "worker").await;
    let rows = menu_rows(menu_event(&opened, "models").expect("the screen"));
    let worker = rows.iter().find(|r| r.0 == "worker").expect("the worker row");
    assert_eq!(worker.1[1], "scripted/scripted-1 · none");
    let picker = menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    let rows = menu_rows(menu_event(&picker, "models.pick").expect("the picker"));
    let model = rows.iter().find(|r| r.0 == "scripted/scripted-1").expect("the model row");
    assert_eq!(model.1[5], "none", "the picker's effort column");
    finish(front, handle).await;
}

#[tokio::test]
async fn cycle_is_unchanged() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    worker_on_scripted(&mut front).await;
    for (from, to) in [(Effort::Low, Effort::Medium), (Effort::Medium, Effort::High), (Effort::High, Effort::Low), (Effort::None, Effort::Low)] {
        models.set_effort(Role::Worker, Some(from)).unwrap();
        let pressed = menu_action(&mut front, "models", Some("worker"), "f", None).await;
        assert!(errors(&pressed).is_empty(), "{pressed:?}");
        assert_eq!(models.effort(Role::Worker), Some(to), "f from {from:?}");
    }
    finish(front, handle).await;
}

#[test]
fn role_of_maps_stages() {
    assert_eq!(role_of(Stage::Plan), Some(Role::Orchestrator));
    assert_eq!(role_of(Stage::Work), Some(Role::Implementor));
    assert_eq!(role_of(Stage::Verify), Some(Role::Reviewer));
    for stage in [Stage::Check, Stage::Checkpoint, Stage::Done] {
        assert_eq!(role_of(stage), None, "{stage:?} makes no model call");
    }
}

#[test]
fn for_stage_follows_session_choice() {
    let models = OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))));
    models.set_effort(Role::Reviewer, Some(Effort::Low)).unwrap();
    assert_eq!(for_stage(&models, Stage::Verify), Some(Effort::Low), "a /model choice wins");
    assert_eq!(for_stage(&models, Stage::Check), None);
    let settings = role_models(json!({"version": 1}));
    assert_eq!(for_stage(&settings, Stage::Work), Some(Effort::Medium), "no choice: the settings");
    settings.set_effort(Role::Implementor, Some(Effort::High)).unwrap();
    assert_eq!(for_stage(&settings, Stage::Work), Some(Effort::High));
}

#[test]
fn raise_steps_and_stops() {
    assert_eq!(raise(Some(Effort::None)), Some(Effort::Low));
    assert_eq!(raise(Some(Effort::Low)), Some(Effort::Medium));
    assert_eq!(raise(Some(Effort::Medium)), Some(Effort::High));
    assert_eq!(raise(Some(Effort::High)), None, "no further level: the ladder moves to its next rung");
}

#[test]
fn shipped_defaults_are_pinned() {
    let models = role_models(json!({"version": 1}));
    let want = [
        (Role::Orchestrator, Effort::High),
        (Role::Implementor, Effort::Medium),
        (Role::Reviewer, Effort::High),
        (Role::Worker, Effort::Low),
        (Role::Utility, Effort::Low),
    ];
    for (role, effort) in want {
        assert_eq!(models.effort(role), Some(effort), "{role:?}");
    }
}
