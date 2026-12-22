//! The registry has no `workflow.agents.*.<field>` key; the seven mailbox keys stay.

use std::fs;

use teff_core::config::schema::presets;
use teff_core::config::schema::Registry;
use teff_core::config::{ConfigError, Target, TeffHome, set};

const TABLE_PREFIX: &str = "workflow.agents.*.";

const MAILBOX: [&str; 7] = [
    "workflow.agents.message_timeout_s",
    "workflow.agents.max_messages_per_agent",
    "workflow.agents.max_deviations_per_agent",
    "workflow.agents.deviation_judge",
    "workflow.agents.deviation_auto_allow",
    "workflow.agents.audit",
    "workflow.agents.digest_max",
];

#[test]
fn registry_has_no_agent_table_keys() {
    let offenders: Vec<&str> = Registry::shared().all().iter().map(|k| k.path).filter(|p| p.starts_with(TABLE_PREFIX)).collect();
    assert!(offenders.is_empty(), "{} agent-table keys still in the registry: {offenders:?}", offenders.len());
}

#[test]
fn mailbox_keys_stay() {
    let registry = Registry::shared();
    for key in MAILBOX {
        assert!(registry.get(key).is_some(), "mailbox key {key} is not in the registry");
    }
}

#[test]
fn config_set_refuses_an_agent_table_key() {
    let tmp = tempfile::tempdir().unwrap();
    let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
    fs::create_dir_all(&home_dir).unwrap();
    fs::create_dir_all(&project_dir).unwrap();
    let home = TeffHome::at(&home_dir);
    let project = teff_store::project::discover(&project_dir).unwrap();
    let file = project.root.join(".teff").join("workflow.toml");

    for (key, value) in [("workflow.agents.worker.models", "[\"a/b\"]"), ("workflow.agents.reviewer.max_turns", "5")] {
        let err = set(&home, &project, key, value, Target::Project).expect_err(key);
        assert!(matches!(err, ConfigError::UnknownKey { .. }), "{key}: {err:?}");
        assert!(!file.exists(), "{key}: wrote {}", file.display());
    }
}

#[test]
fn strict_preset_validates() {
    let strict = presets::load("strict").expect("strict is a shipped preset");
    let problems = strict.validate(Registry::shared());
    assert!(problems.is_empty(), "strict: {problems:?}");
    // The orchestrator deviation stays in the preset as an agent entry, not a registry key.
    let paths: Vec<String> = strict.values().into_iter().map(|v| v.path).collect();
    for leaf in ["require_reason", "on_unapproved", "stop_after"] {
        let want = format!("workflow.agents.orchestrator.deviation.{leaf}");
        assert!(paths.contains(&want), "strict lost {want}: {paths:?}");
    }
}

