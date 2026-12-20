//! The `/model` screen: the model list of a role, inheritance, scope, session-only picks and effort; the decision settings are in `/settings`.

use crate::commands_common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry};
use teff_core::config::{self, Target};
use teff_core::engine::CommandCx;
use teff_core::judge_source::{Chosen, SourceState};
use teff_core::models::Models;
use teff_core::protocol::{Event, FrontEnd, Role, RowMark};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::Effort;

const SCRIPTED: &str = "scripted/scripted-1";
const FREE: &str = "other/free-model:free";

fn user_dir(env: &Env) -> PathBuf {
    env.home()
}

fn project_dir(env: &Env) -> PathBuf {
    env.root.join(".teff")
}

/// The first model a workflow file under `dir` sets for `role`.
fn saved(dir: &Path, role: &str) -> Option<String> {
    for name in ["workflow.json", "workflow.toml"] {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        let file = workflow_file(&path);
        let list = if name.ends_with("json") { &file["roles"][role] } else { &file["agents"][role]["models"] };
        return list.as_array()?.first()?.as_str().map(String::from);
    }
    None
}

fn set_file(env: &Env, key: &str, value: &str, target: Target) {
    config::set(&env.teff_home(), &env.project(), key, value, target).unwrap();
}

/// `/model {role}`: the list of that role's models (`main` is the lead).
async fn open(front: &mut FrontEnd, role: &str) -> Vec<Event> {
    command(front, "model", role).await
}

/// Enter or `s` on `model`'s row of the role's list and, for Enter, the scope.
async fn pick(front: &mut FrontEnd, role: &str, model: &str, session: bool, scope: &str) -> Vec<Event> {
    pick_model(front, role, model, session, scope).await
}

/// The keys of the rows of the role's list.
fn row_keys(events: &[Event]) -> Vec<String> {
    menu_rows(menu_event(events, "models").unwrap_or_else(|| panic!("no models list: {events:?}"))).into_iter().map(|r| r.0).collect()
}

#[tokio::test]
async fn the_screen_is_the_lead_model_list_with_six_role_tabs() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.default", r#"["scripted/scripted-1"]"#, Target::Global);
    let opened = open(&mut front, "").await;
    let Event::Menu { keys, footer, selected, rows, tabs, tab, .. } = menu_event(&opened, "models").unwrap() else {
        unreachable!()
    };
    // the six tabs, each running `/model {role}`; the screen opens on the lead
    let labels: Vec<&str> = tabs.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, ["Lead", "Worker", "Planner", "Writer", "Reviewer", "Helper"]);
    let runs: Vec<&str> = tabs.iter().map(|t| t.run.trim_start_matches('/')).collect();
    assert_eq!(runs, ["model main", "model worker", "model orchestrator", "model implementor", "model reviewer", "model utility"]);
    assert_eq!(*tab, 0);
    // the session and effort keys stay; the tabs replace the hint about `s`
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["enter", "ctrl+s", "ctrl+e", "esc"]);
    assert!(!footer.as_deref().unwrap_or("").contains("s applies to this session only"), "{footer:?}");

    // the list holds models, not roles: one group per provider, a mark on the model in use
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, [FREE, SCRIPTED], "no `use the lead model` row on the lead tab");
    assert!(rows.iter().all(|r| r.group.is_some()), "{rows:?}");
    assert_ne!(rows[0].group, rows[1].group, "two providers, two groups");
    assert_eq!(rows[1].mark, RowMark::On, "the model in use");
    assert_eq!(rows[0].mark, RowMark::None);
    assert_eq!(selected.as_deref(), Some(SCRIPTED), "the list opens on the model in use");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_mark_follows_the_lead_file_and_a_session_pick_and_an_inheriting_role_opens_on_the_same_as_row() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.default", r#"["scripted/scripted-1"]"#, Target::Global);
    pick(&mut front, "utility", FREE, true, "").await;

    let lead = open(&mut front, "main").await;
    assert_eq!(marked_row(&lead, "models").as_deref(), Some(SCRIPTED), "the lead's file model");
    let utility = open(&mut front, "utility").await;
    assert_eq!(marked_row(&utility, "models").as_deref(), Some(FREE), "the session pick");
    assert_eq!(selected_row(&utility, "models").as_deref(), Some(FREE));
    let implementor = open(&mut front, "implementor").await;
    assert_eq!(selected_row(&implementor, "models").as_deref(), Some("-"), "nothing sets it: it follows the lead");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_with_an_effort_shows_it_on_the_model_in_use() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    pick(&mut front, "worker", SCRIPTED, true, "").await;
    menu_action(&mut front, "models", Some(SCRIPTED), "f", None).await;
    let opened = open(&mut front, "worker").await;
    let Some(Event::Menu { rows, .. }) = menu_event(&opened, "models") else { panic!("no list: {opened:?}") };
    let on = rows.iter().find(|r| r.mark == RowMark::On).expect("the model in use is marked");
    assert_eq!(on.key, SCRIPTED);
    assert!(format!("{on:?}").contains("high"), "the effort shows on the row: {on:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_list_has_use_same_as_the_lead_first_and_the_lead_list_has_none() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;

    let worker = open(&mut front, "worker").await;
    assert_eq!(row_keys(&worker), ["-", FREE, SCRIPTED]);
    let Some(Event::Menu { rows, selected, .. }) = menu_event(&worker, "models") else { panic!("no list: {worker:?}") };
    assert!(rows[0].cells[0].starts_with("Use same as"), "{:?}", rows[0]);
    assert_eq!(selected.as_deref(), Some("-"), "an inheriting role starts on the same-as row");

    let main = open(&mut front, "main").await;
    assert_eq!(row_keys(&main), [FREE, SCRIPTED]);
    finish(front, handle).await;
}

#[tokio::test]
async fn picking_then_choosing_a_scope_writes_that_file_and_says_one_sentence() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    open(&mut front, "worker").await;

    let asked = menu_action(&mut front, "models", Some(SCRIPTED), "enter", None).await;
    let scopes: Vec<String> = menu_rows(menu_event(&asked, "models.scope").expect("the scope question")).into_iter().map(|r| r.0).collect();
    assert_eq!(scopes, ["project", "user"]);
    assert_eq!(saved(&project_dir(&env), "worker"), None, "nothing is written before the scope is chosen");

    let done = menu_action(&mut front, "models.scope", Some("project"), "enter", None).await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert_eq!(findings(&done), ["Set Worker model to scripted/scripted-1 (saved to project)", "applies now"]);
    assert_eq!(saved(&project_dir(&env), "worker").as_deref(), Some(SCRIPTED));
    assert_eq!(saved(&user_dir(&env), "worker"), None);
    assert!(menu_event(&done, "models").is_some(), "the list is drawn again: {done:?}");
    assert_eq!(*models.reloads.lock().unwrap(), 1);

    let done = pick(&mut front, "reviewer", FREE, false, "user").await;
    assert_eq!(findings(&done)[0], "Set Reviewer model to other/free-model:free (saved to user)");
    assert_eq!(saved(&user_dir(&env), "reviewer").as_deref(), Some(FREE));
    assert_eq!(saved(&project_dir(&env), "reviewer"), None);

    let done = pick(&mut front, "main", SCRIPTED, false, "user").await;
    assert_eq!(findings(&done)[0], "Set Main model to scripted/scripted-1 (saved to user)");
    assert_eq!(saved(&user_dir(&env), "default").as_deref(), Some(SCRIPTED));
    finish(front, handle).await;
}

#[tokio::test]
async fn a_model_typed_after_the_command_is_the_lead_pick() {
    let env = Env::new();
    let (mut front, handle, _models) = override_session(&env);
    start(&mut front).await;
    let asked = command(&mut front, "model", SCRIPTED).await;
    assert!(errors(&asked).is_empty(), "{asked:?}");
    assert!(menu_event(&asked, "models.scope").is_some(), "where to save it: {asked:?}");
    assert_eq!(saved(&user_dir(&env), "default"), None, "nothing is written before the scope is chosen");
    let done = menu_action(&mut front, "models.scope", Some("user"), "enter", None).await;
    assert_eq!(findings(&done)[0], "Set Main model to scripted/scripted-1 (saved to user)");
    assert_eq!(saved(&user_dir(&env), "default").as_deref(), Some(SCRIPTED));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_saved_model_takes_over_from_a_session_pick() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    pick(&mut front, "worker", FREE, true, "").await;
    assert!(models.current(Role::Worker).is_some());
    let done = pick(&mut front, "worker", SCRIPTED, false, "user").await;
    assert_eq!(findings(&done)[0], "Set Worker model to scripted/scripted-1 (saved to user)");
    assert_eq!(models.current(Role::Worker), None, "the session pick is cleared by the save");
    finish(front, handle).await;
}

#[tokio::test]
async fn use_same_as_the_lead_clears_the_role_and_a_repeat_says_already_uses() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    pick(&mut front, "worker", SCRIPTED, false, "project").await;
    let reloads = *models.reloads.lock().unwrap();

    let repeat = pick(&mut front, "worker", SCRIPTED, false, "project").await;
    assert_eq!(findings(&repeat), ["Worker already uses scripted/scripted-1"]);
    assert_eq!(*models.reloads.lock().unwrap(), reloads, "a repeat writes nothing and reloads nothing");

    let cleared = pick(&mut front, "worker", "-", false, "project").await;
    assert_eq!(findings(&cleared)[0], "Set Worker to use the Main model (saved to project)");
    assert_eq!(saved(&project_dir(&env), "worker"), None);
    let reopened = open(&mut front, "worker").await;
    assert_eq!(selected_row(&reopened, "models").as_deref(), Some("-"), "the role follows the lead again");

    let repeat = pick(&mut front, "worker", "-", false, "project").await;
    assert_eq!(findings(&repeat), ["Worker already uses the Main model"]);

    // a role no file sets and no session pick covers is already on the lead
    let untouched = pick(&mut front, "utility", "-", false, "user").await;
    assert_eq!(findings(&untouched), ["Utility already uses the Main model"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_other_file_still_winning_adds_a_second_sentence() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.worker", r#"["a/project"]"#, Target::Project);

    let done = pick(&mut front, "worker", SCRIPTED, false, "user").await;
    assert_eq!(
        findings(&done)[..2],
        [
            "Set Worker model to scripted/scripted-1 (saved to user)",
            "The project file also sets Worker and still wins"
        ]
    );
    let other = pick(&mut front, "reviewer", SCRIPTED, false, "user").await;
    assert_eq!(findings(&other).len(), 2, "no second sentence without a project value: {other:?}");

    // clearing the project file while the user file sets it hands the role to the user file
    let cleared = pick(&mut front, "worker", "-", false, "project").await;
    assert_eq!(
        findings(&cleared)[..2],
        [
            "Set Worker to use the Main model (saved to project)",
            "The user file also sets Worker, so Worker uses that model"
        ]
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn s_applies_to_this_session_and_writes_nothing() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;

    let done = pick(&mut front, "worker", FREE, true, "").await;
    assert_eq!(findings(&done), ["Set Worker model to other/free-model:free (this session only)"]);
    assert_eq!(models.current(Role::Worker), Some(free_key()));
    assert_eq!(marked_row(&open(&mut front, "worker").await, "models").as_deref(), Some(FREE), "the list marks the session pick");
    assert_eq!(*models.reloads.lock().unwrap(), 0);
    assert_eq!(saved(&user_dir(&env), "worker"), None);
    assert_eq!(saved(&project_dir(&env), "worker"), None);
    assert!(!user_dir(&env).join("workflow.toml").exists() && !user_dir(&env).join("workflow.json").exists());

    let cleared = pick(&mut front, "worker", "-", true, "").await;
    assert_eq!(findings(&cleared), ["Set Worker to use the Main model (this session only)"]);
    assert_eq!(models.current(Role::Worker), None);
    assert_eq!(selected_row(&open(&mut front, "worker").await, "models").as_deref(), Some("-"));

    // a role whose file sets a model keeps it: only the session pick goes
    set_file(&env, "workflow.roles.reviewer", r#"["a/user"]"#, Target::Global);
    pick(&mut front, "reviewer", FREE, true, "").await;
    let cleared = pick(&mut front, "reviewer", "-", true, "").await;
    assert_eq!(findings(&cleared), ["Cleared the Reviewer session pick; Reviewer uses its saved model"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn s_on_the_lead_overrides_only_the_roles_that_inherit_it() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.worker", r#"["a/project"]"#, Target::Project);
    pick(&mut front, "utility", FREE, true, "").await;

    let done = pick(&mut front, "main", SCRIPTED, true, "").await;
    assert_eq!(findings(&done), ["Set Main model to scripted/scripted-1 (this session only)"]);
    let key = teff_core::testing::StaticModels::key();
    assert_eq!(models.current(Role::Implementor), Some(key.clone()));
    assert_eq!(models.current(Role::Reviewer), Some(key));
    assert_eq!(models.current(Role::Worker), None, "the project file's worker stays");
    assert_eq!(models.current(Role::Utility), Some(free_key()), "an earlier session pick stays");
    assert_eq!(marked_row(&open(&mut front, "reviewer").await, "models").as_deref(), Some(SCRIPTED), "the reviewer's list marks it");
    assert_eq!(saved(&user_dir(&env), "default"), None);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_second_s_on_the_lead_wins_for_every_role_that_inherits_it() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.worker", r#"["a/project"]"#, Target::Project);
    pick(&mut front, "utility", FREE, true, "").await;

    pick(&mut front, "main", FREE, true, "").await;
    assert_eq!(models.current(Role::Reviewer), Some(free_key()));
    let done = pick(&mut front, "main", SCRIPTED, true, "").await;
    assert_eq!(findings(&done), ["Set Main model to scripted/scripted-1 (this session only)"]);
    let key = teff_core::testing::StaticModels::key();
    assert_eq!(models.current(Role::Implementor), Some(key.clone()), "the second pick wins");
    assert_eq!(models.current(Role::Reviewer), Some(key));
    assert_eq!(marked_row(&open(&mut front, "reviewer").await, "models").as_deref(), Some(SCRIPTED));
    assert_eq!(models.current(Role::Utility), Some(free_key()), "a role set on its own keeps its model");
    assert_eq!(models.current(Role::Worker), None, "the project file's worker stays");

    // A role the user then picks on its own is no longer the lead's.
    pick(&mut front, "implementor", FREE, true, "").await;
    pick(&mut front, "main", FREE, true, "").await;
    assert_eq!(models.current(Role::Implementor), Some(free_key()));
    assert_eq!(models.current(Role::Reviewer), Some(free_key()));
    pick(&mut front, "implementor", SCRIPTED, true, "").await;
    assert_eq!(marked_row(&open(&mut front, "implementor").await, "models").as_deref(), Some(SCRIPTED));
    pick(&mut front, "main", FREE, true, "").await;
    assert_eq!(models.current(Role::Implementor), Some(teff_core::testing::StaticModels::key()), "its own pick stays");
    finish(front, handle).await;
}

#[tokio::test]
async fn f_cycles_the_effort_and_refuses_a_model_without_reasoning() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;

    pick(&mut front, "worker", FREE, true, "").await;
    let refused = menu_action(&mut front, "models", Some(FREE), "f", None).await;
    assert_eq!(errors(&refused), ["other/free-model:free takes no effort level"]);
    assert_eq!(models.effort(Role::Worker), None);

    pick(&mut front, "worker", SCRIPTED, true, "").await;
    let high = menu_action(&mut front, "models", Some(SCRIPTED), "f", None).await;
    assert_eq!(findings(&high), ["Set Worker effort to high (this session only)"]);
    assert_eq!(models.effort(Role::Worker), Some(Effort::High));
    assert_eq!(selected_row(&high, "models").as_deref(), Some(SCRIPTED), "the list is redrawn on the model in use");
    let low = menu_action(&mut front, "models", Some(SCRIPTED), "f", None).await;
    assert_eq!(findings(&low), ["Set Worker effort to low (this session only)"]);
    assert_eq!(models.effort(Role::Worker), Some(Effort::Low));

    // the lead has no effort of its own
    open(&mut front, "main").await;
    assert_eq!(errors(&menu_action(&mut front, "models", Some(SCRIPTED), "f", None).await).len(), 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_argument_opens_the_list_of_that_role() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    for (typed, at) in [
        ("main", 0),
        ("default", 0),
        ("worker", 1),
        ("orchestrator", 2),
        ("implementor", 3),
        ("reviewer", 4),
        ("utility", 5),
    ] {
        let opened = command(&mut front, "model", typed).await;
        let Event::Menu { tab, tabs, .. } = menu_event(&opened, "models").unwrap() else { unreachable!() };
        assert_eq!((tabs.len(), *tab), (6, at), "/model {typed}");
    }
    finish(front, handle).await;
}

/// A session whose decision source state the test can fill.
fn decision_session(env: &Env) -> (FrontEnd, SessionHandle, Arc<SourceState>) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let state = Arc::new(SourceState::default());
    let put = state.clone();
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        b.put(put);
    });
    (front, handle, state)
}

/// The Decision line `/model list` prints.
async fn decision(front: &mut FrontEnd) -> String {
    let groups = grouped_by(&command(front, "model", "list").await, |l| ["this session", "configured"].contains(&l));
    let line = groups.iter().flat_map(|(_, lines)| lines.iter()).find(|l| l.starts_with("Decision"));
    line.cloned().unwrap_or_else(|| panic!("no Decision line: {groups:?}"))
}

#[tokio::test]
async fn the_decision_line_reads_the_source_the_mode_and_the_cascade() {
    let env = Env::new();
    let (mut front, handle, state) = decision_session(&env);
    start(&mut front).await;

    // nothing configured: the empty state
    assert!(decision(&mut front).await.starts_with("Decision  off  no source"));

    set_file(&env, "workflow.roles.default", r#"["scripted/scripted-1"]"#, Target::Global);

    // a source in use
    state.set_in_use(Some(Chosen { provider: "openrouter".into(), model: "jev-latest".into(), path: None }));
    assert_eq!(decision(&mut front).await, "Decision  remote via openrouter/jev-latest  reviewer: scripted/scripted-1");

    // an explicit list shows its first model
    state.set_in_use(None);
    set_file(&env, "workflow.roles.judge", r#"["vercel/judge-1","vercel/judge-2"]"#, Target::Global);
    set_file(&env, "workflow.roles.reviewer", r#"["a/reviewer"]"#, Target::Global);
    assert_eq!(decision(&mut front).await, "Decision  remote via vercel/judge-1  reviewer: a/reviewer");

    // the cascade off
    set_file(&env, "judge.cascade", "false", Target::Global);
    assert!(decision(&mut front).await.ends_with("reviewer: off"));

    // the mode off wins over everything else
    set_file(&env, "judge.mode", "off", Target::Global);
    assert!(decision(&mut front).await.starts_with("Decision  off"));
    finish(front, handle).await;
}

#[tokio::test]
async fn the_decision_mode_is_a_settings_row_and_the_models_list_has_no_decision_row() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let models = open(&mut front, "").await;
    assert!(!row_keys(&models).iter().any(|k| k == "decision"), "{models:?}");
    let pressed = menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    assert!(menu_event(&pressed, "models.decision").is_none(), "no decision submenu: {pressed:?}");

    let screen = open_setting(&mut front, "").await;
    let menu = menu_event(&screen, SETTINGS_MENU).expect("the settings screen");
    let row = named_row(menu, "Decisions");
    let control = row.control.as_ref().expect("a slider over the three modes");
    let stops: Vec<&str> = control.stops.iter().map(|s| s.value.as_str()).collect();
    assert_eq!(stops, ["auto", "remote", "off"]);
    assert_eq!(control.current, Some(0));

    let found = open_setting(&mut front, "judge.provider").await;
    let row = setting_row(menu_event(&found, SETTINGS_MENU).expect("the search"), "judge.provider");
    assert!(row.control.is_none(), "too many providers for a slider: {row:?}");
    let picked = menu_action(&mut front, SETTINGS_MENU, Some(row.key.as_str()), "enter", None).await;
    let menu = menu_event(&picked, "config.pick").expect("the picker of the provider row");
    let choices: Vec<String> = menu_rows(menu).into_iter().map(|r| r.0).collect();
    assert_eq!(
        choices,
        ["auto", "vercel", "cloudflare-ai-gateway", "tokenrouter", "openrouter", "google", "typesafe", "opencode-go", "opencode"]
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn the_decision_settings_write_the_user_file() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let value = |key: &str| -> Option<String> {
        let (settings, _) = config::load_with_sources(&env.teff_home(), &env.project(), &env.library(), &env.root).ok()?;
        let leaf = config::leaves(&settings, &config::Sources::default()).into_iter().find(|l| l.key == key)?;
        Some(leaf.value.to_string())
    };

    let done = save_setting(&mut front, "judge.mode", "remote").await;
    assert!(errors(&done).is_empty(), "{done:?}");
    let said = findings(&done);
    assert!(said[0].contains(" is now ") && said[0].contains("for all projects"), "{said:?}");
    assert_eq!(value("judge.mode").as_deref(), Some("\"remote\""));
    assert!(user_dir(&env).join("config.toml").exists());
    assert!(row_shows(setting_row(menu_event(&done, SETTINGS_MENU).expect("the screen again"), "judge.mode"), "remote"));

    let done = save_setting(&mut front, "judge.cascade", "false").await;
    assert!(findings(&done)[0].contains(" is now ") && findings(&done)[0].contains("for all projects"), "{done:?}");
    assert_eq!(value("judge.cascade").as_deref(), Some("false"));
    let done = save_setting(&mut front, "judge.cascade", "true").await;
    assert!(findings(&done)[0].contains(" is now ") && findings(&done)[0].contains("for all projects"), "{done:?}");
    assert_eq!(value("judge.cascade").as_deref(), Some("true"));

    let refused = save_setting(&mut front, "judge.mode", "sometimes").await;
    assert_eq!(errors(&refused).len(), 1, "{refused:?}");
    assert_eq!(value("judge.mode").as_deref(), Some("\"remote\""));
    finish(front, handle).await;
}

/// Stands in for `/providers-decisions`, which the binary registers.
struct FakeSource {
    spec: CommandSpec,
}

impl Command for FakeSource {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { teff_core::commands::say(cx, &format!("source menu opened with `{args}`")) })
    }
}

#[tokio::test]
async fn the_decision_source_is_chosen_with_providers_decisions() {
    let env = Env::new();
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        let registry = b.get::<Registry>().expect("the registry is installed");
        registry.register(Arc::new(FakeSource { spec: CommandSpec::new("providers-decisions", "Choose the source", "/providers-decisions") }));
    });
    start(&mut front).await;
    let direct = command(&mut front, "providers-decisions", "").await;
    assert_eq!(findings(&direct), ["source menu opened with ``"]);
    let child = command(&mut front, "providers", "decisions").await;
    assert_eq!(findings(&child), ["source menu opened with ``"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_text_forms_still_work() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;

    let set = findings(&command(&mut front, "model", "worker openrouter/vendor/some-model").await);
    assert_eq!(set, ["Set Worker model to openrouter/vendor/some-model (this session only)"]);
    assert_eq!(models.current(Role::Worker).unwrap().to_string(), "openrouter/vendor/some-model");

    let cleared = findings(&command(&mut front, "model", "worker -").await);
    assert_eq!(cleared, ["Set Worker to use the Main model (this session only)"]);
    assert_eq!(models.current(Role::Worker), None);

    let main = errors(&command(&mut front, "model", "default x/y").await);
    assert!(main[0].contains("/model main"), "{main:?}");
    assert!(errors(&command(&mut front, "model", "main x/y").await)[0].contains("/model main"));
    assert_eq!(errors(&command(&mut front, "model", "decision x/y").await).len(), 1, "the decision has no model to pick here");
    let unknown = errors(&command(&mut front, "model", "nope").await);
    assert!(unknown[0].starts_with("unknown role `nope`; usage: /model "), "{unknown:?}");
    assert!(errors(&command(&mut front, "model", "nope x/y").await)[0].contains("unknown role `nope`"));
    assert!(errors(&command(&mut front, "model", "worker nonsense").await)[0].contains("is not provider/model"));

    // list prints the roles, the files and the Decision line
    let groups = grouped_by(&command(&mut front, "model", "list").await, |l| ["this session", "configured"].contains(&l));
    let titles: Vec<&str> = groups.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(titles, ["this session", "configured"]);
    let last = groups[0].1.last().unwrap();
    assert!(last.starts_with("Decision  off  no source"), "{last:?}");
    finish(front, handle).await;
}
