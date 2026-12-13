//! The registry has no `workflow.agents.*.<field>` key; the seven mailbox keys stay.

use std::fs;
use std::path::PathBuf;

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

fn manifest_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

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

#[test]
fn settings_page_has_no_agent_table_rows() {
    let path = manifest_path("../../docs/settings.md");
    let doc = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let rows: Vec<&str> = doc.lines().filter(|l| l.contains(TABLE_PREFIX)).collect();
    assert!(rows.is_empty(), "{} agent-table rows in docs/settings.md, first: {:?}", rows.len(), rows.first());
    for key in MAILBOX {
        assert!(doc.contains(key), "docs/settings.md lost {key}");
    }
}

#[test]
fn tiers_have_no_agent_table_entries() {
    let path = manifest_path("src/config/schema/tiers.toml");
    let data = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let entries: Vec<&str> = data.lines().filter(|l| l.contains(TABLE_PREFIX)).collect();
    assert!(entries.is_empty(), "{} agent-table entries in tiers.toml, first: {:?}", entries.len(), entries.first());
    for key in MAILBOX {
        assert!(data.contains(&format!("path = \"{key}\"")), "tiers.toml lost {key}");
    }
}
