//! `/cache` in a scripted session: rows with values and sources, `c` and `d` at project and
//! global scope on `config.toml`, and a write that reaches the next request together with the
//! miss reason it records.

use crate::commands_common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use commands_common::*;
use serde_json::{Value, json};
use teff_core::commands::confirm::{self, Scope};
use teff_core::config;
use teff_core::facts::{FactKind, Facts};
use teff_core::models::RoleModels;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::{CacheTtl, Provider, Secret, StopReason, StreamEvent, Usage};
use teff_store::rows;

fn session(env: &Env) -> (FrontEnd, SessionHandle, Arc<OverrideModels>) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let shared = models.clone();
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(shared);
    });
    (front, handle, models)
}

fn json_file(path: &std::path::Path) -> Value {
    serde_json::to_value(toml::from_str::<toml::Table>(&std::fs::read_to_string(path).unwrap()).unwrap()).unwrap()
}

/// Whether the `config.toml` in `dir` has a `[cache]` table.
fn sets_cache(dir: &std::path::Path) -> bool {
    std::fs::read_to_string(dir.join("config.toml")).unwrap_or_default().contains("[cache]")
}

fn row(events: &[Event], agent: &str) -> (Vec<String>, bool) {
    let Some(Event::Menu { rows, .. }) = menu_event(events, "cache") else { panic!("no /cache menu: {events:?}") };
    let r = rows.iter().find(|r| r.key == agent).unwrap();
    (r.cells.clone(), r.dim)
}

/// `c` on `agent`, then `scope`, `key`, and `value` (a fixed value's row, or a number typed).
async fn customize(front: &mut FrontEnd, agent: &str, scope: &str, key: &str, value: &str) -> Vec<Event> {
    let scopes = menu_action(front, "cache", Some(agent), "c", None).await;
    assert!(menu_event(&scopes, "cache.scope").is_some(), "{scopes:?}");
    let keys = menu_action(front, "cache.scope", Some(scope), "enter", None).await;
    assert!(menu_event(&keys, "cache.key").is_some(), "{keys:?}");
    let values = menu_action(front, "cache.key", Some(key), "enter", None).await;
    assert!(menu_event(&values, "cache.value").is_some(), "{values:?}");
    if key == "min prefix" {
        menu_action(front, "cache.value", Some("min_prefix_tokens"), "enter", Some(value)).await
    } else {
        menu_action(front, "cache.value", Some(value), "enter", None).await
    }
}

async fn inherit(front: &mut FrontEnd, agent: &str, scope: &str) -> Vec<Event> {
    let scopes = menu_action(front, "cache", Some(agent), "d", None).await;
    assert!(menu_event(&scopes, "cache.scope").is_some(), "{scopes:?}");
    menu_action(front, "cache.scope", Some(scope), "enter", None).await
}

#[tokio::test]
async fn cache_shows_every_agent_type_with_values_and_sources() {
    let env = Env::new();
    let (mut front, handle, _) = session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "cache", "").await;
    let Some(Event::Menu { rows, columns, keys, .. }) = menu_event(&opened, "cache") else { panic!("{opened:?}") };
    assert_eq!(*columns, ["agent", "cache", "ttl", "breakpoints", "min prefix"]);
    let names: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(names, ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"]);
    let keys: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(keys, ["c", "d", "esc"]);
    assert_eq!(
        row(&opened, "orchestrator").0,
        ["orchestrator", "on (built-in)", "1h (built-in)", "auto (built-in)", "provider (built-in)"]
    );
    assert_eq!(row(&opened, "worker").0[2], "5m (built-in)");
    assert_eq!(row(&opened, "utility").0[1], "off (built-in)");
    assert_eq!(
        row(&opened, "default"),
        (
            ["default", "on (built-in)", "5m (built-in)", "auto (built-in)", "provider (built-in)"].map(String::from).to_vec(),
            true
        )
    );
    assert!(rows.iter().all(|r| r.dim), "nothing set: every row built-in");

    let listed = command(&mut front, "help", "cache").await;
    assert!(findings(&listed).iter().any(|l| l.contains("/cache")), "/help cache prints its usage: {listed:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn c_and_d_at_project_scope_write_and_clear_the_project_config() {
    let env = Env::new();
    let (mut front, handle, models) = session(&env);
    start(&mut front).await;
    command(&mut front, "cache", "").await;

    let done = customize(&mut front, "worker", "project", "ttl", "1h").await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert!(findings(&done).contains(&"applies now".to_string()), "{done:?}");
    assert!(findings(&done).contains(&confirm::set("Default caching ttl", "1h", Scope::Project)), "{done:?}");
    assert_eq!(*models.reloads.lock().unwrap(), 1);
    let project = env.root.join(".teff").join("config.toml");
    assert_eq!(json_file(&project)["cache"], json!({"ttl": "1h"}));
    assert!(!sets_cache(&env.home()), "the global file is untouched");
    let (cells, dim) = row(&done, "worker");
    assert_eq!(cells[2], "1h (project config)");
    assert!(!dim);
    let Some(Event::Menu { selected, .. }) = menu_event(&done, "cache") else { unreachable!() };
    assert_eq!(selected.as_deref(), Some("worker"), "the menu re-renders on the row");

    let cleared = inherit(&mut front, "worker", "project").await;
    assert!(errors(&cleared).is_empty(), "{cleared:?}");
    assert!(findings(&cleared).contains(&confirm::cleared("Default caching", Scope::Project)), "{cleared:?}");
    assert!(findings(&cleared).contains(&"applies now".to_string()));
    assert!(json_file(&project).get("cache").is_none(), "{}", json_file(&project));
    let (cells, dim) = row(&cleared, "worker");
    assert_eq!(cells[2], "5m (built-in)");
    assert!(dim);

    let again = inherit(&mut front, "worker", "project").await;
    assert_eq!(findings(&again), ["Default caching is not set in the project file"]);
    assert_eq!(*models.reloads.lock().unwrap(), 2, "no reload without a write");
    finish(front, handle).await;
}

#[tokio::test]
async fn every_row_writes_the_one_config_table_at_global_scope() {
    let env = Env::new();
    let (mut front, handle, _) = session(&env);
    start(&mut front).await;
    command(&mut front, "cache", "").await;

    let done = customize(&mut front, "reviewer", "global", "enabled", "false").await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert_eq!(json_file(&env.home().join("config.toml"))["cache"], json!({"enabled": false}));
    assert_eq!(row(&done, "reviewer").0[1], "off (global config)");
    assert_eq!(row(&done, "worker").0[1], "off (global config)", "it holds for every agent type");

    let done = customize(&mut front, "default", "global", "breakpoints", "tools").await;
    assert!(errors(&done).is_empty(), "{done:?}");
    let toml = std::fs::read_to_string(env.home().join("config.toml")).unwrap();
    assert!(toml.contains("[cache]") && toml.contains("breakpoints = \"tools\""), "{toml}");
    assert_eq!(row(&done, "default").0[3], "tools (global config)");
    assert_eq!(row(&done, "worker").0[3], "tools (global config)", "agent types inherit the default row");
    let done = customize(&mut front, "default", "project", "min prefix", "4096").await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert_eq!(row(&done, "default").0[4], "4096 (project config)");

    let cleared = inherit(&mut front, "default", "global").await;
    assert!(findings(&cleared).contains(&confirm::cleared("Default caching", Scope::User)), "{cleared:?}");
    let toml = std::fs::read_to_string(env.home().join("config.toml")).unwrap();
    assert!(!toml.contains("[cache]"), "{toml}");
    assert_eq!(row(&cleared, "default").0[3], "auto (built-in)");
    assert_eq!(row(&cleared, "default").0[4], "4096 (project config)", "the project file keeps its own");
    finish(front, handle).await;
}

#[tokio::test]
async fn min_prefix_is_typed_checked_against_its_bound_and_esc_goes_back() {
    let env = Env::new();
    let (mut front, handle, models) = session(&env);
    start(&mut front).await;
    command(&mut front, "cache", "").await;

    menu_action(&mut front, "cache", Some("worker"), "c", None).await;
    menu_action(&mut front, "cache.scope", Some("project"), "enter", None).await;
    let prompt = menu_action(&mut front, "cache.key", Some("min prefix"), "enter", None).await;
    let Some(Event::Menu { keys, .. }) = menu_event(&prompt, "cache.value") else { panic!("{prompt:?}") };
    let enter = keys.iter().find(|k| k.key == "enter").and_then(|k| k.prompt.clone()).unwrap();
    assert_eq!(enter.label, "min prefix (0-1000000)", "the bound in the label");
    let refused = menu_action(&mut front, "cache.value", Some("min_prefix_tokens"), "enter", Some("2000000")).await;
    let err = errors(&refused);
    assert_eq!(err.len(), 1, "{refused:?}");
    assert!(err[0].contains("cache.min_prefix_tokens") && err[0].contains("between 0 and 1000000"), "{err:?}");
    assert!(!sets_cache(&env.root.join(".teff")), "nothing written");
    assert_eq!(*models.reloads.lock().unwrap(), 0);
    assert!(menu_event(&refused, "cache").is_some(), "back to the rows");

    // esc at each step returns to the rows without writing.
    menu_action(&mut front, "cache", Some("worker"), "c", None).await;
    let back = menu_action(&mut front, "cache.scope", Some("project"), "esc", None).await;
    assert!(menu_event(&back, "cache").is_some());
    menu_action(&mut front, "cache", Some("worker"), "c", None).await;
    menu_action(&mut front, "cache.scope", Some("global"), "enter", None).await;
    menu_action(&mut front, "cache.key", Some("ttl"), "enter", None).await;
    let back = menu_action(&mut front, "cache.value", Some("1h"), "esc", None).await;
    let Some(Event::Menu { selected, .. }) = menu_event(&back, "cache") else { panic!("{back:?}") };
    assert_eq!(selected.as_deref(), Some("worker"));
    assert!(!sets_cache(&env.home()));
    finish(front, handle).await;
}

/// A text answer that read nothing from the cache.
fn cold_reply(text: &str) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta(text.into()),
        StreamEvent::Usage(Usage {
            input: 100,
            output: 5,
            ..Default::default()
        }),
        StreamEvent::Done {
            stop: StopReason::EndTurn,
            model_served: None,
        },
    ]
}

#[tokio::test]
async fn a_ttl_set_through_cache_reaches_the_next_request_and_misses_are_recorded() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[providers.fa]\nbase_url = \"http://127.0.0.1:1/v1\"\nformat = \"chat_completions\"\n[cache]\nttl = \"5m\"\n",
    )
    .unwrap();
    std::fs::write(
        env.home().join("workflow.json"),
        r#"{"version": 1, "roles": {"orchestrator": ["fa/one"]}}"#,
    )
    .unwrap();
    let settings = Arc::new(config::load(&env.teff_home(), &env.project(), &env.library()).unwrap());
    let registry = teff_core::providers::registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let script = ScriptedProvider::new(vec![cold_reply("first"), cold_reply("second")]);
    let scripts: HashMap<String, Arc<dyn Provider>> = HashMap::from([("one".to_string(), Arc::new(script.clone()) as Arc<dyn Provider>)]);
    let models = Arc::new(RoleModels::from_parts(
        settings,
        registry,
        env.tmp.path().join("exhausted.json"),
        Arc::new(move |_entry, model, _key| Ok(scripts[&model.id].clone())),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    ));
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    let (sid, _) = start(&mut front).await;
    let prompt = |front: &mut FrontEnd| {
        let ops = front.ops.clone();
        async move { ops.send(Op::UserPrompt { images: Vec::new(), text: "hi".into() }).await.unwrap() }
    };

    prompt(&mut front).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    command(&mut front, "cache", "").await;
    let set = customize(&mut front, "orchestrator", "global", "ttl", "1h").await;
    assert!(errors(&set).is_empty(), "{set:?}");
    assert!(findings(&set).contains(&"applies now".to_string()));
    prompt(&mut front).await;
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;

    let reqs = script.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].cache_ttl, CacheTtl::FiveMinutes);
    assert_eq!(reqs[1].cache_ttl, CacheTtl::OneHour, "no restart needed");

    // The local provider caches nothing: the first call writes (no reason), the second misses.
    let db = env.db();
    let usage = db.read(|c| rows::usage(c, &sid.0)).unwrap();
    let misses: Vec<Option<&str>> = usage.iter().map(|u| u.cache_miss.as_deref()).collect();
    assert_eq!(misses, [None, Some("not_cached")]);
    let facts = Facts::new(Arc::new(db));
    let model_misses: Vec<Value> = [1, 2]
        .into_iter()
        .flat_map(|turn| facts.for_turn(&sid, turn).unwrap())
        .filter(|f| f.fact.kind == FactKind::Model)
        .map(|f| f.fact.detail.unwrap()["cache_miss"].clone())
        .collect();
    assert_eq!(model_misses, [Value::Null, json!("not_cached")]);
}
