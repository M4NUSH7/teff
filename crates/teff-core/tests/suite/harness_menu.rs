//! `/harness`: rows, session toggles, saves with comments kept, locks and apply messages.

use crate::commands_common;

use std::sync::Arc;

use commands_common::*;
use teff_core::commands::confirm::{self, Scope};
use teff_core::protocol::{Event, FrontEnd};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};

fn session(env: &Env) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    })
}

fn global(env: &Env, name: &str, text: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join(name), text).unwrap();
}

fn project(env: &Env, name: &str, text: &str) {
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(env.root.join(".teff").join(name), text).unwrap();
}

fn cells(events: &[Event], key: &str) -> Vec<String> {
    menu_rows(menu_event(events, "harness").unwrap_or_else(|| panic!("no harness menu in {events:?}")))
        .into_iter()
        .find(|r| r.0 == key)
        .unwrap_or_else(|| panic!("no row {key}"))
        .1
}

/// The text of the last `harness` status note among `events`.
fn note(events: &[Event]) -> Option<String> {
    events.iter().rev().find_map(|e| match e {
        Event::StatusNote { key, text } if key == "harness" => Some(text.clone()),
        _ => None,
    })
}

#[tokio::test]
async fn the_panel_lists_every_control_and_tuning_key_with_value_and_origin() {
    let env = Env::new();
    global(&env, "config.toml", "[context]\ncompact_at = 0.5\n");
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "harness", "").await;
    let Some(Event::Menu { rows, keys, .. }) = menu_event(&opened, "harness") else { panic!("{opened:?}") };
    assert_eq!(rows.len(), 25, "7 controls, 6 prompt blocks, plan, judge, style, context");
    for want in [
        "harness.rtk", "harness.cut", "harness.read_trim", "harness.search_shape", "harness.stubs",
        "harness.compaction", "harness.memory_inject", "harness.prompt.sot", "harness.prompt.turn_state",
        "plan.enforce", "plan.roles.worker", "local.judge", "general.output_style",
        "context.shell_output_max", "context.compact_at", "context.memory_budget", "context.stub_after_turns",
    ] {
        assert!(rows.iter().any(|r| r.key == want), "{want}");
    }
    for want in ["space", "enter", "s", "S", "esc"] {
        assert!(keys.iter().any(|k| k.key == want), "key {want}");
    }
    let rtk = cells(&opened, "harness.rtk");
    assert_eq!(rtk[1], "true");
    assert!(!rtk[2].contains("session"), "{rtk:?}");
    assert_eq!(rtk[3], "(true|false)");
    let compact = cells(&opened, "context.compact_at");
    assert_eq!(compact[1], "0.5");
    assert_eq!(compact[2], "global", "the layer that set it");
    assert_eq!(compact[3], "(0-1)");
    finish(front, handle).await;
}

#[tokio::test]
async fn space_toggles_a_control_for_the_session_and_the_status_note_counts_what_is_off() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    let (_, started) = start(&mut front).await;
    assert_eq!(note(&started), None, "nothing is off at start: no note");
    command(&mut front, "harness", "").await;

    let off = menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await;
    assert!(errors(&off).is_empty(), "{off:?}");
    assert_eq!(note(&off).as_deref(), Some("harness: 1 off"));
    assert_eq!(cells(&off, "harness.rtk")[1], "false");
    assert_eq!(cells(&off, "harness.rtk")[2], "session");
    assert!(findings(&off).contains(&"Turned RTK off for this session".to_string()), "{off:?}");

    let two = menu_action(&mut front, "harness", Some("harness.prompt.sot"), "space", None).await;
    assert_eq!(note(&two).as_deref(), Some("harness: 2 off"));

    let budget = command(&mut front, "budget", "").await;
    let controls = menu_rows(menu_event(&budget, "budget").expect("the budget menu"))
        .into_iter()
        .find(|r| r.1[0] == "controls off")
        .expect("a controls row next to spend");
    assert_eq!(controls.1[1], "rtk, prompt.sot");

    menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await;
    let on = menu_action(&mut front, "harness", Some("harness.prompt.sot"), "space", None).await;
    assert_eq!(note(&on).as_deref(), Some(""), "an empty note clears the status line");
    assert!(!env.home().join("config.toml").exists(), "a toggle writes nothing");
    assert!(!env.root.join(".teff").join("config.toml").exists());
    finish(front, handle).await;
}

#[tokio::test]
async fn a_control_that_starts_off_shows_in_the_first_status_note() {
    let env = Env::new();
    global(&env, "config.toml", "[harness]\nrtk = false\ncut = false\n");
    let (mut front, handle) = session(&env);
    let (_, started) = start(&mut front).await;
    assert_eq!(note(&started).as_deref(), Some("harness: 2 off"));
    finish(front, handle).await;
}

#[tokio::test]
async fn s_saves_to_the_project_file_and_keeps_its_comments() {
    let env = Env::new();
    let before = "# the project's harness\n[harness]\n# shell rewriting\nrtk = true # inline\ncut = true\n";
    project(&env, "config.toml", before);
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "harness", "").await;
    menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await;

    let saved = menu_action(&mut front, "harness", Some("harness.rtk"), "s", None).await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    assert!(findings(&saved).contains(&"Turned RTK off for this project".to_string()), "{saved:?}");
    assert!(!findings(&saved).iter().any(|l| l.contains(".teff") || l.contains("config.toml")), "{saved:?}");
    let text = std::fs::read_to_string(env.root.join(".teff").join("config.toml")).unwrap();
    assert!(text.contains("rtk = false"), "{text}");
    for kept in ["# the project's harness", "# shell rewriting", "# inline", "cut = true"] {
        assert!(text.contains(kept), "{kept} in {text}");
    }
    assert!(!env.home().join("config.toml").exists(), "the global file is untouched");
    finish(front, handle).await;
}

#[tokio::test]
async fn capital_s_saves_to_the_global_file_and_a_tuning_key_applies_next_session() {
    let env = Env::new();
    global(&env, "config.toml", "# my settings\n[context]\n# when to compact\ncompact_at = 0.6 # default\n");
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "harness", "").await;

    let held = menu_action(&mut front, "harness", Some("context.compact_at"), "enter", Some("0.4")).await;
    assert!(errors(&held).is_empty(), "{held:?}");
    let want = confirm::label("context.compact_at");
    assert!(
        findings(&held).contains(&format!(
            "Set {want} to 0.4 (held until the next session; s saves it to the project, S to your user file)"
        )),
        "{held:?}"
    );
    let row = cells(&held, "context.compact_at");
    assert_eq!((row[1].as_str(), row[2].as_str()), ("0.4", "pending"));

    let refused = menu_action(&mut front, "harness", Some("context.compact_at"), "enter", Some("1.5")).await;
    assert!(errors(&refused).iter().any(|e| e.contains("context.compact_at")), "{refused:?}");
    assert_eq!(cells(&refused, "context.compact_at")[1], "0.4", "a refused value changes nothing");

    let saved = menu_action(&mut front, "harness", Some("context.compact_at"), "S", None).await;
    assert!(errors(&saved).is_empty(), "{saved:?}");
    let said = findings(&saved);
    assert!(said.contains(&confirm::set(&confirm::label("context.compact_at"), "0.4", Scope::User)), "{said:?}");
    assert!(said.contains(&"applies next session".to_string()), "{said:?}");
    assert!(!said.contains(&"applies now".to_string()), "{said:?}");
    let text = std::fs::read_to_string(env.home().join("config.toml")).unwrap();
    assert!(text.contains("compact_at = 0.4"), "{text}");
    for kept in ["# my settings", "# when to compact", "# default"] {
        assert!(text.contains(kept), "{kept} in {text}");
    }
    assert!(!env.root.join(".teff").join("config.toml").exists(), "the project file is untouched");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_key_locked_by_the_global_file_is_marked_and_cannot_be_loosened() {
    let env = Env::new();
    global(&env, "workflow.toml", "version = 2\n\n[policy]\nlock = [\"plan.enforce\"]\n");
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "harness", "").await;
    assert!(cells(&opened, "plan.enforce")[2].contains("locked by global"), "{opened:?}");
    assert!(!cells(&opened, "plan.roles.worker")[2].contains("locked"), "only the named key");

    let toggled = menu_action(&mut front, "harness", Some("plan.enforce"), "space", None).await;
    assert!(errors(&toggled).iter().any(|e| e.contains("locked by global")), "{toggled:?}");
    assert_eq!(cells(&toggled, "plan.enforce")[1], "true", "the value is unchanged");

    let typed = menu_action(&mut front, "harness", Some("plan.enforce"), "enter", Some("false")).await;
    assert!(errors(&typed).iter().any(|e| e.contains("locked by global")), "{typed:?}");

    let saved = menu_action(&mut front, "harness", Some("plan.enforce"), "s", None).await;
    assert!(errors(&saved).is_empty(), "saving the value it already has tightens nothing and loosens nothing: {saved:?}");

    // an unlocked neighbour still toggles
    let other = menu_action(&mut front, "harness", Some("plan.roles.reviewer"), "space", None).await;
    assert!(errors(&other).is_empty(), "{other:?}");
    assert_eq!(cells(&other, "plan.roles.reviewer")[1], "true");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_toggle_that_is_not_a_bool_is_refused() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "harness", "").await;
    let toggled = menu_action(&mut front, "harness", Some("context.compact_at"), "space", None).await;
    assert!(errors(&toggled).iter().any(|e| e.contains("not a toggle")), "{toggled:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn the_config_menu_says_applies_now_only_for_keys_the_session_re_reads() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    command(&mut front, "config", "").await;

    let live = menu_action(&mut front, "config", Some("harness.cut"), "enter", Some("false")).await;
    assert!(errors(&live).is_empty(), "{live:?}");
    assert!(findings(&live).contains(&"applies now".to_string()), "{live:?}");
    assert!(!findings(&live).contains(&"applies next session".to_string()), "{live:?}");

    let judge = menu_action(&mut front, "config", Some("local.judge"), "enter", Some("off")).await;
    assert!(findings(&judge).contains(&"applies now".to_string()), "{judge:?}");

    let later = menu_action(&mut front, "config", Some("general.output_style"), "enter", Some("descriptive")).await;
    assert!(errors(&later).is_empty(), "{later:?}");
    assert!(findings(&later).contains(&"applies next session".to_string()), "{later:?}");
    assert!(!findings(&later).contains(&"applies now".to_string()), "{later:?}");
    finish(front, handle).await;
}
