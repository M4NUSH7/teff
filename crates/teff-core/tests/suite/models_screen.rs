//! The `/model` screen: rows, inheritance, scope, session-only picks, effort and the Decision row.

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
use teff_core::protocol::{Event, FrontEnd, Role};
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

fn rows_of(events: &[Event], menu: &str) -> Vec<(String, Vec<String>)> {
    menu_rows(menu_event(events, menu).unwrap_or_else(|| panic!("no {menu}: {events:?}")))
}

fn cells(events: &[Event], row: &str) -> Vec<String> {
    rows_of(events, "models").into_iter().find(|r| r.0 == row).unwrap().1
}

async fn open(front: &mut FrontEnd) -> Vec<Event> {
    command(front, "model", "").await
}

/// Enter or `s` on `row`, the model in the picker and, for Enter, the scope.
async fn pick(front: &mut FrontEnd, row: &str, model: &str, session: bool, scope: &str) -> Vec<Event> {
    let key = if session { "s" } else { "enter" };
    open(front).await;
    menu_action(front, "models", Some(row), key, None).await;
    let picked = menu_action(front, "models.pick", Some(model), "enter", None).await;
    if session {
        return picked;
    }
    menu_action(front, "models.scope", Some(scope), "enter", None).await
}

#[tokio::test]
async fn the_screen_has_seven_rows_in_order_and_every_role_inherits_main() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let opened = open(&mut front).await;
    let Event::Menu { title, columns, keys, footer, selected, .. } = menu_event(&opened, "models").unwrap() else {
        unreachable!()
    };
    assert_eq!(title, "Models");
    assert_eq!(columns, &["role", "model", "set in"]);
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["enter", "s", "f", "esc"]);
    assert_eq!(footer.as_deref(), Some("Enter saves to the file you choose; s applies to this session only"));
    assert_eq!(*selected, None);

    let rows = rows_of(&opened, "models");
    let keys: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(keys, ["main", "orchestrator", "implementor", "worker", "reviewer", "utility", "decision"]);
    let labels: Vec<&str> = rows.iter().map(|r| r.1[0].as_str()).collect();
    assert_eq!(labels, ["Main", "Orchestrator", "Implementor", "Worker", "Reviewer", "Utility", "Decision"]);
    assert_eq!(rows[0].1, ["Main", "not set", "-"]);
    for row in &rows[1..6] {
        assert_eq!(row.1[1..], ["inherits Main", "-"], "{row:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn the_rows_show_what_the_files_and_the_session_set() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    set_file(&env, "workflow.roles.default", r#"["a/main"]"#, Target::Global);
    set_file(&env, "workflow.roles.worker", r#"["a/project"]"#, Target::Project);
    set_file(&env, "workflow.roles.reviewer", r#"["a/user"]"#, Target::Global);
    pick(&mut front, "utility", SCRIPTED, true, "").await;

    let opened = open(&mut front).await;
    assert_eq!(cells(&opened, "main"), ["Main", "a/main", "user"]);
    assert_eq!(cells(&opened, "worker"), ["Worker", "a/project", "project"]);
    assert_eq!(cells(&opened, "reviewer"), ["Reviewer", "a/user", "user"]);
    assert_eq!(cells(&opened, "utility"), ["Utility", SCRIPTED, "session"]);
    assert_eq!(cells(&opened, "implementor"), ["Implementor", "inherits Main", "-"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_with_an_effort_shows_it_after_the_model() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    pick(&mut front, "worker", SCRIPTED, true, "").await;
    menu_action(&mut front, "models", Some("worker"), "f", None).await;
    let opened = open(&mut front).await;
    assert_eq!(cells(&opened, "worker"), ["Worker", "scripted/scripted-1 · high", "session"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_opens_the_picker_with_use_same_as_main_first_and_not_on_main() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;

    let worker = menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    let Event::Menu { columns, .. } = menu_event(&worker, "models.pick").unwrap() else { unreachable!() };
    assert_eq!(columns, &["model", "variant", "ctx", "tools", "img", "effort", "price"]);
    let rows = rows_of(&worker, "models.pick");
    let keys: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(keys, ["-", FREE, SCRIPTED]);
    assert_eq!(rows[0].1[0], "Use same as Main");
    let Event::Menu { selected, .. } = menu_event(&worker, "models.pick").unwrap() else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("-"), "an inheriting role starts on the Main row");

    let main = menu_action(&mut front, "models", Some("main"), "enter", None).await;
    let keys: Vec<String> = rows_of(&main, "models.pick").into_iter().map(|r| r.0).collect();
    assert_eq!(keys, [FREE, SCRIPTED]);
    finish(front, handle).await;
}

#[tokio::test]
async fn picking_then_choosing_a_scope_writes_that_file_and_says_one_sentence() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;

    menu_action(&mut front, "models", Some("worker"), "enter", None).await;
    let asked = menu_action(&mut front, "models.pick", Some(SCRIPTED), "enter", None).await;
    let scopes: Vec<String> = rows_of(&asked, "models.scope").into_iter().map(|r| r.0).collect();
    assert_eq!(scopes, ["project", "user"]);
    assert_eq!(saved(&project_dir(&env), "worker"), None, "nothing is written before the scope is chosen");

    let done = menu_action(&mut front, "models.scope", Some("project"), "enter", None).await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert_eq!(findings(&done), ["Set Worker model to scripted/scripted-1 (saved to project)", "applies now"]);
    assert_eq!(saved(&project_dir(&env), "worker").as_deref(), Some(SCRIPTED));
    assert_eq!(saved(&user_dir(&env), "worker"), None);
    assert_eq!(cells(&done, "worker"), ["Worker", SCRIPTED, "project"]);
    assert_eq!(*models.reloads.lock().unwrap(), 1);

    let done = pick(&mut front, "reviewer", FREE, false, "user").await;
    assert_eq!(findings(&done)[0], "Set Reviewer model to other/free-model:free (saved to user)");
    assert_eq!(saved(&user_dir(&env), "reviewer").as_deref(), Some(FREE));
    assert_eq!(saved(&project_dir(&env), "reviewer"), None);
    assert_eq!(cells(&done, "reviewer"), ["Reviewer", FREE, "user"]);

    let done = pick(&mut front, "main", SCRIPTED, false, "user").await;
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
async fn use_same_as_main_clears_the_role_and_a_repeat_says_already_uses() {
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
    assert_eq!(cells(&cleared, "worker"), ["Worker", "inherits Main", "-"]);

    let repeat = pick(&mut front, "worker", "-", false, "project").await;
    assert_eq!(findings(&repeat), ["Worker already uses the Main model"]);

    // a role no file sets and no session pick covers is already on Main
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
    assert_eq!(cells(&done, "worker"), ["Worker", FREE, "session"]);
    assert_eq!(*models.reloads.lock().unwrap(), 0);
    assert_eq!(saved(&user_dir(&env), "worker"), None);
    assert_eq!(saved(&project_dir(&env), "worker"), None);
    assert!(!user_dir(&env).join("workflow.toml").exists() && !user_dir(&env).join("workflow.json").exists());

    let cleared = pick(&mut front, "worker", "-", true, "").await;
    assert_eq!(findings(&cleared), ["Set Worker to use the Main model (this session only)"]);
    assert_eq!(models.current(Role::Worker), None);
    assert_eq!(cells(&cleared, "worker"), ["Worker", "inherits Main", "-"]);

    // a role whose file sets a model keeps it: only the session pick goes
    set_file(&env, "workflow.roles.reviewer", r#"["a/user"]"#, Target::Global);
    pick(&mut front, "reviewer", FREE, true, "").await;
    let cleared = pick(&mut front, "reviewer", "-", true, "").await;
    assert_eq!(findings(&cleared), ["Cleared the Reviewer session pick; Reviewer uses its saved model"]);
    assert_eq!(cells(&cleared, "reviewer"), ["Reviewer", "a/user", "user"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn s_on_main_overrides_only_the_roles_that_inherit_it() {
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
    assert_eq!(cells(&done, "reviewer"), ["Reviewer", SCRIPTED, "session"]);
    assert_eq!(cells(&done, "worker"), ["Worker", "a/project", "project"]);
    assert_eq!(cells(&done, "main"), ["Main", "not set", "-"], "Main itself is a file value");
    assert_eq!(saved(&user_dir(&env), "default"), None);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_second_s_on_main_wins_for_every_role_that_inherits_it() {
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
    assert_eq!(cells(&done, "reviewer"), ["Reviewer", SCRIPTED, "session"]);
    assert_eq!(models.current(Role::Utility), Some(free_key()), "a role set on its own keeps its model");
    assert_eq!(models.current(Role::Worker), None, "the project file's worker stays");

    // A role the user then picks on its own is no longer Main's.
    pick(&mut front, "implementor", FREE, true, "").await;
    pick(&mut front, "main", FREE, true, "").await;
    assert_eq!(models.current(Role::Implementor), Some(free_key()));
    assert_eq!(models.current(Role::Reviewer), Some(free_key()));
    let done = pick(&mut front, "implementor", SCRIPTED, true, "").await;
    assert_eq!(cells(&done, "implementor"), ["Implementor", SCRIPTED, "session"]);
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
    let refused = menu_action(&mut front, "models", Some("worker"), "f", None).await;
    assert_eq!(errors(&refused), ["other/free-model:free takes no effort level"]);
    assert_eq!(models.effort(Role::Worker), None);

    pick(&mut front, "worker", SCRIPTED, true, "").await;
    let high = menu_action(&mut front, "models", Some("worker"), "f", None).await;
    assert_eq!(findings(&high), ["Set Worker effort to high (this session only)"]);
    assert_eq!(models.effort(Role::Worker), Some(Effort::High));
    let Event::Menu { selected, .. } = menu_event(&high, "models").unwrap() else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("worker"), "the screen is redrawn on the same row");
    let low = menu_action(&mut front, "models", Some("worker"), "f", None).await;
    assert_eq!(findings(&low), ["Set Worker effort to low (this session only)"]);
    assert_eq!(models.effort(Role::Worker), Some(Effort::Low));

    // Main and Decision have no effort of their own
    assert_eq!(errors(&menu_action(&mut front, "models", Some("main"), "f", None).await).len(), 1);
    assert_eq!(errors(&menu_action(&mut front, "models", Some("decision"), "f", None).await).len(), 1);
    finish(front, handle).await;
}

#[tokio::test]
async fn a_role_argument_opens_the_screen_on_that_row() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    for (typed, row) in [("worker", "worker"), ("main", "main"), ("default", "main"), ("decision", "decision")] {
        let opened = command(&mut front, "model", typed).await;
        let Event::Menu { selected, .. } = menu_event(&opened, "models").unwrap() else { unreachable!() };
        assert_eq!(selected.as_deref(), Some(row), "/model {typed}");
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

fn decision(events: &[Event]) -> Vec<String> {
    cells(events, "decision")
}

#[tokio::test]
async fn the_decision_row_reads_the_source_the_mode_the_consent_and_the_cascade() {
    let env = Env::new();
    let (mut front, handle, state) = decision_session(&env);
    start(&mut front).await;

    // nothing configured: the empty state
    assert_eq!(decision(&open(&mut front).await), ["Decision", "off", "no source: press Enter to choose"]);

    // consent given but no source yet
    set_file(&env, "judge.consent.google", "true", Target::Global);
    set_file(&env, "workflow.roles.default", r#"["scripted/scripted-1"]"#, Target::Global);
    assert_eq!(
        decision(&open(&mut front).await),
        ["Decision", "off: no source", "consent: yes; reviewer: scripted/scripted-1"]
    );

    // a source in use
    state.set_in_use(Some(Chosen { provider: "openrouter".into(), model: "jev-latest".into(), path: None }));
    assert_eq!(
        decision(&open(&mut front).await),
        ["Decision", "remote via openrouter/jev-latest", "consent: yes; reviewer: scripted/scripted-1"]
    );

    // consent not given, with the source still known
    set_file(&env, "judge.consent.google", "false", Target::Global);
    assert_eq!(
        decision(&open(&mut front).await),
        ["Decision", "off: no consent", "consent: not given; reviewer: scripted/scripted-1"]
    );

    // an explicit list shows its first model
    state.set_in_use(None);
    set_file(&env, "judge.consent.google", "true", Target::Global);
    set_file(&env, "workflow.roles.judge", r#"["vercel/judge-1","vercel/judge-2"]"#, Target::Global);
    set_file(&env, "workflow.roles.reviewer", r#"["a/reviewer"]"#, Target::Global);
    assert_eq!(
        decision(&open(&mut front).await),
        ["Decision", "remote via vercel/judge-1", "consent: yes; reviewer: a/reviewer"]
    );

    // the cascade off
    set_file(&env, "judge.cascade", "false", Target::Global);
    assert_eq!(decision(&open(&mut front).await)[2], "consent: yes; reviewer: off");

    // the mode off wins over everything else
    set_file(&env, "judge.mode", "off", Target::Global);
    assert_eq!(decision(&open(&mut front).await)[1], "off");
    finish(front, handle).await;
}

#[tokio::test]
async fn enter_on_the_decision_row_opens_the_submenu() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;
    let opened = menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    let Event::Menu { title, columns, rows, .. } = menu_event(&opened, "models.decision").unwrap() else {
        unreachable!()
    };
    assert_eq!(title, "Decision model");
    assert_eq!(columns, &["setting", "now"]);
    let table: Vec<(&str, &[String])> = rows.iter().map(|r| (r.key.as_str(), r.cells.as_slice())).collect();
    assert_eq!(table[0], ("mode", &["Mode".to_string(), "auto".to_string()][..]));
    assert_eq!(table[1], ("consent", &["Consent".to_string(), "no".to_string()][..]));
    assert_eq!(table[2], ("cascade", &["Reviewer cascade".to_string(), "on".to_string()][..]));
    assert_eq!(table[3], ("source", &["Gateway".to_string(), "auto (none in use)".to_string()][..]));
    let choices = |i: usize| rows[i].prompt.as_ref().map(|p| p.choices.clone());
    assert_eq!(choices(0), Some(vec!["auto".into(), "remote".into(), "off".into()]));
    assert_eq!(choices(1), Some(vec!["yes".into(), "no".into()]));
    assert_eq!(choices(2), Some(vec!["on".into(), "off".into()]));
    assert_eq!(choices(3), None, "the source row opens its own command");
    assert_eq!(rows[0].prompt.as_ref().unwrap().initial, "auto");
    finish(front, handle).await;
}

#[tokio::test]
async fn each_editable_decision_row_writes_the_user_file() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;
    menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    let value = |key: &str| -> Option<String> {
        let (settings, _) = config::load_with_sources(&env.teff_home(), &env.project(), &env.library(), &env.root).ok()?;
        let leaf = config::leaves(&settings, &config::Sources::default()).into_iter().find(|l| l.key == key)?;
        Some(leaf.value.to_string())
    };

    let done = menu_action(&mut front, "models.decision", Some("mode"), "enter", Some("remote")).await;
    assert_eq!(findings(&done)[0], "Set Decision mode to remote (saved to user)");
    assert_eq!(value("judge.mode").as_deref(), Some("\"remote\""));
    assert!(user_dir(&env).join("config.toml").exists());
    assert_eq!(rows_of(&done, "models.decision")[0].1, ["Mode", "remote"]);

    let done = menu_action(&mut front, "models.decision", Some("consent"), "enter", Some("yes")).await;
    assert_eq!(findings(&done)[0], "Decision questions may now leave this machine (saved to user)");
    assert_eq!(value("judge.consent.google").as_deref(), Some("true"));
    assert_eq!(value("judge.consent.jev").as_deref(), Some("true"));
    assert_eq!(rows_of(&done, "models.decision")[1].1, ["Consent", "yes"]);

    let done = menu_action(&mut front, "models.decision", Some("consent"), "enter", Some("no")).await;
    assert_eq!(findings(&done)[0], "Decision questions no longer leave this machine (saved to user)");
    assert_eq!(value("judge.consent.google").as_deref(), Some("false"));
    assert_eq!(value("judge.consent.jev").as_deref(), Some("false"));

    let done = menu_action(&mut front, "models.decision", Some("cascade"), "enter", Some("off")).await;
    assert_eq!(findings(&done)[0], "Turned the reviewer cascade off (saved to user)");
    assert_eq!(value("judge.cascade").as_deref(), Some("false"));
    let done = menu_action(&mut front, "models.decision", Some("cascade"), "enter", Some("on")).await;
    assert_eq!(findings(&done)[0], "Turned the reviewer cascade on (saved to user)");
    assert_eq!(value("judge.cascade").as_deref(), Some("true"));

    let refused = menu_action(&mut front, "models.decision", Some("mode"), "enter", Some("sometimes")).await;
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
async fn the_source_row_runs_providers_decisions_or_names_the_cli() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;
    menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    let missing = menu_action(&mut front, "models.decision", Some("source"), "enter", None).await;
    assert_eq!(findings(&missing), ["Choose the source with: teff config judge.jev_gateway <id>"]);
    assert!(missing.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == "models.decision")));
    finish(front, handle).await;

    let env = Env::new();
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        let registry = b.get::<Registry>().expect("the registry is installed");
        registry.register(Arc::new(FakeSource { spec: CommandSpec::new("providers-decisions", "Choose the source", "/providers-decisions") }));
    });
    start(&mut front).await;
    open(&mut front).await;
    menu_action(&mut front, "models", Some("decision"), "enter", None).await;
    let ran = menu_action(&mut front, "models.decision", Some("source"), "enter", None).await;
    assert_eq!(findings(&ran), ["source menu opened with ``"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn s_on_the_decision_row_says_it_is_always_saved() {
    let env = Env::new();
    let (mut front, handle, models) = override_session(&env);
    start(&mut front).await;
    open(&mut front).await;
    let said = menu_action(&mut front, "models", Some("decision"), "s", None).await;
    assert_eq!(findings(&said), ["Decision settings are always saved; there is no session-only form"]);
    assert!(menu_event(&said, "models.pick").is_none());
    assert_eq!(*models.reloads.lock().unwrap(), 0);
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
    let shown = cells(&open(&mut front).await, "worker");
    assert_eq!(shown, ["Worker", "openrouter/vendor/some-model", "session"]);

    let cleared = findings(&command(&mut front, "model", "worker -").await);
    assert_eq!(cleared, ["Set Worker to use the Main model (this session only)"]);
    assert_eq!(models.current(Role::Worker), None);

    let main = errors(&command(&mut front, "model", "default x/y").await);
    assert!(main[0].contains("/model main"), "{main:?}");
    assert!(errors(&command(&mut front, "model", "main x/y").await)[0].contains("/model main"));
    assert!(errors(&command(&mut front, "model", "decision x/y").await)[0].contains("/model decision"));
    let unknown = errors(&command(&mut front, "model", "nope").await);
    assert!(unknown[0].starts_with("unknown role `nope`; usage: /model "), "{unknown:?}");
    assert!(errors(&command(&mut front, "model", "nope x/y").await)[0].contains("unknown role `nope`"));
    assert!(errors(&command(&mut front, "model", "worker nonsense").await)[0].contains("is not provider/model"));

    // list prints the roles, the files and the Decision line
    let groups = grouped(&command(&mut front, "model", "list").await);
    let titles: Vec<&str> = groups.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(titles, ["this session", "configured"]);
    let last = groups[0].1.last().unwrap();
    assert!(last.starts_with("Decision  off  no source"), "{last:?}");
    finish(front, handle).await;
}
