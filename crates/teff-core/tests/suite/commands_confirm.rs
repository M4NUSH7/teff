//! The confirmation sentences (`confirm.rs`) and every producer of unit 05 that uses them:
//! `/workflow`, `/cache`, `/harness`, `/agent-config*`, `/sot` and the reload failure.

use crate::commands_common;

use commands_common::*;
use teff_core::commands::confirm::{self, TRUSTED_NOTE};
use teff_core::commands::settings_index;
use teff_core::protocol::Event;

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
