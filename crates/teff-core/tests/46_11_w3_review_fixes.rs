//! 46-11: the confirmed findings of the 46-W3 review.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::fs;
use std::path::PathBuf;

use commands_common::{command, finish, menu_event, start};
use config_common::{Env, got};
use teff_core::config::schema::Registry;
use teff_core::config::{ConfigError, TrustState, migrate};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

/// A v1 file whose one key moves to `config.toml`.
const JSON: &str = r#"{"output_style":"descriptive"}"#;
const CONFIG: &str = "[judge]\ntimeout_ms = 2500\n";

/// A global folder with `JSON` and `CONFIG`, and the three paths a migration may create or change.
fn migration() -> (Env, PathBuf, PathBuf, PathBuf) {
    let env = Env::new();
    let json = env.write_home("workflow.json", JSON);
    let config = env.write_home("config.toml", CONFIG);
    let backup = config.with_file_name("config.toml.bak");
    (env, json, config, backup)
}

#[test]
fn migrate_failed_config_write_leaves_no_backup() {
    let (env, json, config, backup) = migration();
    let plan = migrate::plan(env.home.root()).unwrap();
    assert!(plan.converted.config.is_some(), "the key moves to config.toml");
    let writable = fs::metadata(&config).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    fs::set_permissions(&config, read_only).unwrap();

    let result = migrate::write(&plan);
    fs::set_permissions(&config, writable).unwrap();

    assert!(result.is_err(), "a read-only config.toml cannot be written");
    assert!(!backup.exists(), "no backup is left to block a retry");
    assert!(!plan.toml.exists());
    assert_eq!(fs::read_to_string(&config).unwrap(), CONFIG);
    assert_eq!(fs::read_to_string(&json).unwrap(), JSON);

    migrate::write(&plan).unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), CONFIG);
    assert!(plan.toml.exists() && !json.exists());
}

#[test]
fn migrate_failed_rename_restores_the_config() {
    let (env, json, config, backup) = migration();
    let mut plan = migrate::plan(env.home.root()).unwrap();
    // A backup name inside a folder that does not exist makes the last rename fail.
    plan.backup = env.home.root().join("missing").join("workflow.json.bak");

    assert!(migrate::write(&plan).is_err());
    assert_eq!(fs::read_to_string(&config).unwrap(), CONFIG);
    assert!(!backup.exists());
    assert!(!plan.toml.exists());
    assert_eq!(fs::read_to_string(&json).unwrap(), JSON);
}

#[test]
fn migrate_refuses_before_writing_when_config_backup_exists() {
    let (env, json, config, backup) = migration();
    env.write_home("config.toml.bak", "older");
    let plan = migrate::plan(env.home.root()).unwrap();

    assert!(migrate::write(&plan).is_err());
    assert!(!plan.toml.exists());
    assert_eq!(fs::read_to_string(&config).unwrap(), CONFIG);
    assert_eq!(fs::read_to_string(&backup).unwrap(), "older");
    assert!(json.exists());

    // A `workflow.toml` that appeared since the plan shows the refusal comes before its creation.
    env.global_toml("version = 2\n");
    let error = migrate::write(&plan).unwrap_err().to_string();
    assert!(error.contains("config.toml.bak already exists"), "{error}");
}

#[test]
fn user_lock_holds_agent_on_unapproved() {
    let env = Env::new();
    env.global_toml(
        "version = 2\n\n[policy]\nlock = [\"workflow.agents.*.deviation.on_unapproved\"]\n\n[agents.orchestrator.deviation]\non_unapproved = \"kill\"\n",
    );
    let project = |value: &str| env.project_toml(&format!("[agents.orchestrator.deviation]\non_unapproved = \"{value}\"\n"));
    let key = "workflow.agents.orchestrator.deviation.on_unapproved";

    project("refuse");
    let error = env.layers(&[], &Registry::builtin()).expect_err("a looser value must be refused");
    let ConfigError::At { msg, .. } = error else { panic!("expected an error with a position, got {error:?}") };
    assert!(msg.contains("locked in") && msg.contains(key) && msg.contains("is looser than"), "{msg}");

    project("kill");
    let layered = env.layers(&[], &Registry::builtin()).unwrap();
    assert!(layered.warnings.is_empty(), "{:?}", layered.warnings);
    assert_eq!(got(&layered, key).0, toml::Value::String("kill".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_clear_key_is_labelled_clear() {
    let env = commands_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let events = command(&mut front, "cache", "").await;
    let Some(Event::Menu { keys, .. }) = menu_event(&events, "cache") else { panic!("no /cache menu: {events:?}") };
    let label = keys.iter().find(|k| k.key == "d").map(|k| k.label.as_str());
    assert_eq!(label, Some("clear"));
    finish(front, handle).await;
}

#[test]
fn project_file_cannot_grant_consent() {
    let env = Env::new();
    env.write_project(".teff/config.toml", "[judge.consent]\ngoogle = true\njev = true\n");

    let (settings, _) = env.load();
    assert!(!settings.config.judge.consent.google && !settings.config.judge.consent.jev);
    assert!(matches!(settings.trust, TrustState::NeedsApproval { .. }), "{:?}", settings.trust);

    env.approve();
    let (settings, _) = env.load();
    assert!(settings.config.judge.consent.google && settings.config.judge.consent.jev, "an approval is the user's own decision");
}

#[test]
fn project_file_may_still_lower_consent_without_approval() {
    let env = Env::new();
    env.write_home("config.toml", "[judge.consent]\ngoogle = true\njev = true\n");
    env.write_project(".teff/config.toml", "[judge.consent]\ngoogle = false\n");

    let (settings, _) = env.load();
    assert!(!settings.config.judge.consent.google && settings.config.judge.consent.jev);
    assert_eq!(settings.trust, TrustState::NotNeeded);
}
