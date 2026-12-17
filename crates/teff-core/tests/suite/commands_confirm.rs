//! The confirmation sentences (`confirm.rs`) and every producer of unit 05 that uses them:
//! `/workflow`, `/cache`, `/harness`, `/agent-config*`, `/sot` and the reload failure.

use crate::commands_common;

use commands_common::*;
use teff_core::commands::confirm::{self, Scope, TRUSTED_NOTE};
use teff_core::commands::settings_index;
use teff_core::protocol::{Event, FrontEnd};
use teff_core::sot::SOT_MENU;

/// A sentence names no file and prints no raw `key = value`.
fn clean(lines: &[String]) {
    for l in lines {
        for bad in [".teff", ".toml", ".json", "~/", "<project>", ":\\", " = "] {
            assert!(!l.contains(bad), "{bad:?} in {l:?}");
        }
    }
}

fn said(events: &[Event]) -> Vec<String> {
    findings(events).into_iter().filter(|l| !l.starts_with("applies ")).collect()
}

/// A saved value answers `<label> is now <value>, for <place>`.
fn saved_in_words(line: &str, place: &str) -> bool {
    line.contains(" is now ") && line.contains(place) && !line.contains("saved to")
}

#[test]
fn every_builder_produces_its_stated_sentence() {
    assert_eq!(confirm::set("Worker model", "acme/fast-1", Scope::Project), "Set Worker model to acme/fast-1 (saved to project)");
    assert_eq!(confirm::set("Worker model", "acme/fast-1", Scope::User), "Set Worker model to acme/fast-1 (saved to user)");
    assert_eq!(confirm::set("Output style", "terse", Scope::Session), "Set Output style to terse (this session only)");
    assert_eq!(confirm::kept("Worker", "the Main model"), "Worker already uses the Main model");
    assert_eq!(confirm::inherits("Reviewer", "Main", Scope::Session), "Set Reviewer to use the Main model (this session only)");
    assert_eq!(confirm::inherits("Worker", "Main", Scope::Project), "Set Worker to use the Main model (saved to project)");
    assert_eq!(confirm::cleared("Worker model", Scope::Project), "Cleared Worker model (saved to project)");
    assert_eq!(confirm::toggled("RTK", false, Scope::Project), "RTK is now off, for this project");
    assert_eq!(confirm::toggled("RTK", true, Scope::User), "RTK is now on, for all projects");
    let session = confirm::toggled("RTK", true, Scope::Session);
    assert!(session.contains("RTK") && session.contains("on") && session.contains("this session"), "{session}");
    assert_eq!(
        confirm::key_saved("acme", "a1b2", "stored in the system keychain"),
        "API key saved for acme (ends a1b2), stored in the system keychain"
    );
    assert_eq!(confirm::scope_phrase(Scope::User), "saved to user");
    assert_eq!(confirm::scope_phrase(Scope::Project), "saved to project");
    assert_eq!(confirm::scope_phrase(Scope::Session), "this session only");
    assert_eq!(
        TRUSTED_NOTE,
        "This setting is part of the project's approved surface; teff asks for approval again at the next start."
    );
}

#[test]
fn labels_come_from_the_settings_index_and_roles_are_capitalised() {
    for key in ["context.compact_at", "general.output_style", "workflow.gate.pass"] {
        assert_eq!(confirm::label(key), settings_index::title(key), "{key}");
        assert!(!confirm::label(key).contains('.') && !confirm::label(key).contains('_'), "{key}");
    }
    assert_eq!(confirm::role("worker"), "Worker");
    assert_eq!(confirm::role("default"), "Main");
    assert_eq!(confirm::role_model("worker"), "Worker model");
    assert_eq!(confirm::role_model("default"), "Main model");
}

#[tokio::test]
async fn a_workflow_edit_says_the_label_the_value_and_the_scope() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    let done = menu_action(&mut front, "workflow", Some("workflow.gate.pass"), "e", Some("0.9")).await;
    assert!(errors(&done).is_empty(), "{done:?}");
    assert_eq!(said(&done).len(), 1, "{done:?}");
    assert!(saved_in_words(&said(&done)[0], "for this project"), "{done:?}");
    clean(&said(&done));

    let checks = menu_action(&mut front, "workflow", Some("workflow.checks.test"), "e", Some("cargo test")).await;
    assert_eq!(said(&checks).last().map(String::as_str), Some(TRUSTED_NOTE), "{checks:?}");
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "workflow-global", "").await;
    let global = menu_action(&mut front, "workflow-global", Some("workflow.gate.pass"), "e", Some("0.9")).await;
    assert_eq!(said(&global).len(), 1, "{global:?}");
    assert!(saved_in_words(&said(&global)[0], "for all projects"), "{global:?}");
    finish(front, handle).await;
}

async fn customize(front: &mut FrontEnd, agent: &str, scope: &str, key: &str, value: &str) -> Vec<Event> {
    menu_action(front, "cache", Some(agent), "c", None).await;
    menu_action(front, "cache.scope", Some(scope), "enter", None).await;
    menu_action(front, "cache.key", Some(key), "enter", None).await;
    menu_action(front, "cache.value", Some(value), "enter", None).await
}

async fn inherit(front: &mut FrontEnd, agent: &str, scope: &str) -> Vec<Event> {
    menu_action(front, "cache", Some(agent), "d", None).await;
    menu_action(front, "cache.scope", Some(scope), "enter", None).await
}

#[tokio::test]
async fn cache_set_clear_and_not_set_are_sentences_without_a_path() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "cache", "").await;

    let set = customize(&mut front, "worker", "project", "ttl", "1h").await;
    assert_eq!(said(&set).len(), 1, "{set:?}");
    assert!(saved_in_words(&said(&set)[0], "for this project"), "{set:?}");
    let cleared = inherit(&mut front, "worker", "project").await;
    assert_eq!(said(&cleared), ["Cleared Default caching (saved to project)"]);
    let again = inherit(&mut front, "worker", "project").await;
    assert_eq!(said(&again), ["Default caching is not set in the project file"]);
    let user = inherit(&mut front, "worker", "global").await;
    assert_eq!(said(&user), ["Default caching is not set in the user file"]);
    for events in [&set, &cleared, &again, &user] {
        clean(&said(events));
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn harness_boolean_session_held_and_save_are_sentences() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "harness", "").await;

    let off = menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await;
    assert!(said(&off).iter().any(|l| l.contains("RTK") && l.contains("off") && l.contains("this session")), "{off:?}");
    let project = menu_action(&mut front, "harness", Some("harness.rtk"), "s", None).await;
    assert!(said(&project).contains(&"RTK is now off, for this project".to_string()), "{project:?}");
    let user = menu_action(&mut front, "harness", Some("harness.rtk"), "S", None).await;
    assert!(said(&user).contains(&"RTK is now off, for all projects".to_string()), "{user:?}");

    let held = menu_action(&mut front, "harness", Some("context.compact_at"), "enter", Some("0.4")).await;
    let label = confirm::label("context.compact_at");
    let want = format!("Set {label} to 0.4 (held until the next session; s saves it to the project, S to your user file)");
    assert!(said(&held).contains(&want), "{held:?}");
    let saved = menu_action(&mut front, "harness", Some("context.compact_at"), "S", None).await;
    assert!(said(&saved).iter().any(|l| saved_in_words(l, "for all projects")), "{saved:?}");
    for events in [&off, &project, &user, &held, &saved] {
        clean(&said(events));
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn agent_config_already_inherit_and_set_are_sentences() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "agent-config", "").await;

    let already = menu_action(&mut front, "agent-config", Some("worker"), "d", None).await;
    assert_eq!(said(&already), ["Worker already uses the Main model"]);
    menu_action(&mut front, "agent-config", Some("worker"), "c", None).await;
    menu_action(&mut front, "agent-config.scope", Some("project"), "enter", None).await;
    let set = menu_action(&mut front, "agent-config.model", Some("scripted/scripted-1"), "enter", None).await;
    assert_eq!(said(&set), ["Set Worker model to scripted/scripted-1 (saved to project)"]);
    let inherit = menu_action(&mut front, "agent-config", Some("worker"), "d", None).await;
    assert_eq!(said(&inherit), ["Set Worker to use the Main model (saved to project)"]);
    for events in [&already, &set, &inherit] {
        clean(&said(events));
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn sot_saved_is_a_sentence() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        env.root.join(".teff/sot.toml"),
        "[[keyword]]\nname = \"AUTH\"\ndescription = \"Login and sessions\"\n",
    )
    .unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "sot", "").await;
    let events = menu_action(&mut front, SOT_MENU, Some("AUTH"), "n", Some("BILLING: Invoices and payments")).await;
    assert_eq!(said(&events), ["Saved the keyword vocabulary (takes effect in the next session)"]);
    clean(&said(&events));
    finish(front, handle).await;
}

#[tokio::test]
async fn a_write_the_session_cannot_reload_says_so_in_a_sentence() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    command(&mut front, "workflow", "roles").await;
    std::fs::write(env.root.join(".teff/config.toml"), "[[[ not toml").unwrap();
    let done = menu_action(&mut front, "workflow", Some("workflow.gate.pass"), "e", Some("0.9")).await;
    let errs = errors(&done);
    assert!(errs.iter().any(|e| e.starts_with("Saved, but the running session could not reload: ")), "{done:?}");
    assert!(!errs.iter().any(|e| e.contains("written, but")), "{errs:?}");
    finish(front, handle).await;
}
