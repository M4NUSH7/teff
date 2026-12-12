//! `workflow.json` v1 to `workflow.toml` v2 (20/01 behaviour 6 and 7): same settings, JSON kept as `.bak`.

use crate::config_common;

use std::fs;
use std::path::Path;

use config_common::{Env, copy_dir, fixture, got};
use teff_core::config::layers::{self, Format};
use teff_core::config::schema::Registry;
use teff_core::config::{self, Checks, DEFAULT_WORKFLOW_JSON, TrustState, migrate};

/// Every effective setting except those a removed key of the JSON moves to in `config.toml`.
fn dump(env: &Env) -> Vec<(String, serde_json::Value)> {
    let (s, sources) = env.load();
    config::leaves(&s, &sources)
        .into_iter()
        .filter(|l| l.key != "general.output_style" && !l.key.starts_with("cache."))
        .map(|l| (l.key, l.value))
        .collect()
}

fn migrate_dir(dir: &Path) -> migrate::Plan {
    let plan = migrate::plan(dir).unwrap();
    migrate::write(&plan).unwrap();
    plan
}

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap()
}

fn fixture_json(name: &str) -> String {
    fs::read_to_string(fixture("migrate").join(name).join("workflow.json")).unwrap()
}

const FIXTURES: [&str; 2] = ["solo-dev", "team"];

#[test]
fn the_v01_default_migrates_to_the_same_settings() {
    let env = Env::new();
    env.write_home("workflow.json", DEFAULT_WORKFLOW_JSON);
    let before = dump(&env);
    let plan = migrate_dir(env.home.root());
    assert_eq!(dump(&env), before);

    let written = fs::read_to_string(&plan.toml).unwrap();
    assert!(written.contains("version = 2"), "{written}");
    assert!(written.contains("preset = \"classic\""), "{written}");
    assert!(!plan.json.exists(), "the JSON is renamed");
    assert_eq!(fs::read_to_string(&plan.backup).unwrap(), DEFAULT_WORKFLOW_JSON);
    assert_eq!(layers::workflow_path(env.home.root()).1, Format::Toml);
}

#[test]
fn the_project_init_workflow_migrates_to_the_same_settings() {
    let env = Env::new();
    env.write_home("workflow.json", &teff_core::project_init::workflow_json(&Checks::default()));
    let before = dump(&env);
    migrate_dir(env.home.root());
    assert_eq!(dump(&env), before);
}

#[test]
fn an_empty_workflow_migrates_to_a_file_of_version_and_preset() {
    let env = Env::new();
    env.write_home("workflow.json", "{}");
    let before = dump(&env);
    let plan = migrate_dir(env.home.root());
    assert_eq!(dump(&env), before);
    let t = table(&fs::read_to_string(&plan.toml).unwrap());
    assert_eq!(t["version"].as_integer(), Some(2));
    assert_eq!(t["preset"].as_str(), Some("classic"));
}

#[test]
fn a_dry_run_plan_writes_nothing() {
    let env = Env::new();
    env.write_home("workflow.json", DEFAULT_WORKFLOW_JSON);
    let plan = migrate::plan(env.home.root()).unwrap();
    assert!(plan.converted.toml.contains("preset = \"classic\""));
    assert!(plan.json.exists());
    assert!(!plan.toml.exists());
    assert!(!plan.backup.exists());
}

#[test]
fn the_real_world_files_keep_every_setting_when_migrated_globally() {
    for name in FIXTURES {
        let env = Env::new();
        env.write_home("workflow.json", &fixture_json(name));
        let before = dump(&env);
        migrate_dir(env.home.root());
        assert_eq!(dump(&env), before, "{name}");
    }
}

#[test]
fn the_round_trip_through_load_layers_gives_the_same_values() {
    let keys = [
        "workflow.roles.orchestrator",
        "workflow.roles.implementor",
        "workflow.roles.judge",
        "workflow.agents.reviewer.models",
        "workflow.agents.reviewer.mcp",
        "workflow.mcp.worker",
        "workflow.git.base",
        "workflow.git.protect",
        "workflow.budget.session_usd",
        "workflow.checks.test",
    ];
    let reg = Registry::default();
    let env = Env::new();
    env.write_home("workflow.json", &fixture_json("solo-dev"));
    let before: Vec<_> = keys.iter().map(|k| got(&env.layers(&[], &reg).unwrap(), k).0).collect();
    migrate_dir(env.home.root());
    let after = env.layers(&[], &reg).unwrap();
    for (k, want) in keys.iter().zip(before) {
        assert_eq!(got(&after, k).0, want, "{k}");
    }
    // The values now come from the TOML file, with a line.
    let (_, origin) = after.get("workflow.git.base").unwrap();
    assert!(origin.line.is_some());
}

#[test]
fn roles_and_mcp_lists_move_under_agents() {
    let env = Env::new();
    env.write_home("workflow.json", &fixture_json("solo-dev"));
    let plan = migrate::plan(env.home.root()).unwrap();
    let t = table(&plan.converted.toml);
    assert!(!t.contains_key("roles") && !t.contains_key("mcp"), "{}", plan.converted.toml);
    assert!(!t.contains_key("output_style"));
    let agents = t["agents"].as_table().unwrap();
    assert_eq!(agents["orchestrator"]["models"].as_array().map(Vec::len), Some(1));
    assert_eq!(agents["implementor"]["models"].as_array().map(Vec::len), Some(2));
    assert_eq!(agents["judge"]["models"][0].as_str(), Some("acme/judge-small"));
    assert_eq!(agents["worker"]["mcp"][0].as_str(), Some("docs"));
    assert_eq!(agents["reviewer"]["mcp"].as_array().map(Vec::len), Some(2));
    // output_style moves to config.toml, with a note.
    assert!(plan.converted.notes.iter().any(|n| n.contains("output_style")), "{:?}", plan.converted.notes);
    let config = plan.converted.config.as_deref().map(table).expect("a new config.toml");
    assert_eq!(config["general"]["output_style"].as_str(), Some("descriptive"));
}

#[test]
fn mailbox_scalars_stay_scalars_beside_the_agent_tables() {
    let env = Env::new();
    env.write_home("workflow.json", &fixture_json("team"));
    let plan = migrate::plan(env.home.root()).unwrap();
    let t = table(&plan.converted.toml);
    let agents = t["agents"].as_table().unwrap();
    assert_eq!(agents["message_timeout_s"].as_integer(), Some(300));
    assert_eq!(agents["audit"].as_bool(), Some(false));
    assert!(agents["orchestrator"]["models"].is_array());
    assert!(agents["orchestrator"]["mcp"].is_array());
    assert!(!t.contains_key("hooks"), "{}", plan.converted.toml);
    let note = "hooks was not carried over: hooks are read from config.toml now; move these 2 entries there as [[hooks]] tables";
    assert!(plan.converted.notes.iter().any(|n| n == note), "{:?}", plan.converted.notes);
}

#[test]
fn a_dollar_brace_in_a_v1_check_stays_literal() {
    let env = Env::new();
    env.write_home("workflow.json", &fixture_json("team"));
    assert_eq!(env.load().0.workflow.checks.test.as_deref(), Some("make test PKG=${PKG}"));
    migrate_dir(env.home.root());
    assert_eq!(env.load().0.workflow.checks.test.as_deref(), Some("make test PKG=${PKG}"));
}

#[test]
fn a_migrated_project_asks_for_approval_again_and_keeps_its_other_settings() {
    let env = Env::new();
    copy_dir(&fixture("migrate").join("team"), &env.root().join(".teff"));
    let (before, _) = env.load();
    assert!(matches!(before.trust, TrustState::NeedsApproval { .. }));
    migrate_dir(&env.root().join(".teff"));
    let (after, _) = env.load();
    assert!(matches!(after.trust, TrustState::NeedsApproval { .. }));
    assert_eq!(after.workflow.gate, before.workflow.gate);
    assert_eq!(after.workflow.review, before.workflow.review);
    // Approved, the checks and hooks of the TOML file apply.
    env.approve();
    let (approved, _) = env.load();
    assert_eq!(approved.workflow.checks.test.as_deref(), Some("make test PKG=${PKG}"));
}

#[test]
fn a_refused_value_is_not_carried_over_and_the_settings_stay_equal() {
    let env = Env::new();
    env.write_home("workflow.json", r#"{"version":1,"gate":{"pass":7},"git":{"base":"x"}}"#);
    let before = dump(&env);
    let plan = migrate::plan(env.home.root()).unwrap();
    assert!(plan.converted.notes.iter().any(|n| n.contains("gate.pass")), "{:?}", plan.converted.notes);
    migrate::write(&plan).unwrap();
    assert_eq!(dump(&env), before);
}

#[test]
fn nothing_is_written_when_the_backup_name_is_taken() {
    let env = Env::new();
    let json = env.write_home("workflow.json", DEFAULT_WORKFLOW_JSON);
    env.write_home("workflow.json.bak", "older");
    let plan = migrate::plan(env.home.root()).unwrap();
    assert!(migrate::write(&plan).is_err());
    assert!(json.exists());
    assert!(!plan.toml.exists());
    assert_eq!(fs::read_to_string(env.home.root().join("workflow.json.bak")).unwrap(), "older");
}

#[test]
fn an_existing_workflow_toml_or_a_missing_json_is_an_error() {
    let env = Env::new();
    assert!(migrate::plan(env.home.root()).is_err(), "no workflow.json");
    env.write_home("workflow.json", DEFAULT_WORKFLOW_JSON);
    env.global_toml("version = 2\n");
    let e = migrate::plan(env.home.root()).unwrap_err();
    assert!(e.to_string().contains("already exists"), "{e}");
}

#[test]
fn a_broken_json_is_an_error_that_names_it() {
    let env = Env::new();
    let json = env.write_home("workflow.json", "{ not json");
    let e = migrate::plan(env.home.root()).unwrap_err();
    assert!(e.to_string().contains(&json.display().to_string()), "{e}");
    assert!(!env.home.root().join("workflow.toml").exists());
}
