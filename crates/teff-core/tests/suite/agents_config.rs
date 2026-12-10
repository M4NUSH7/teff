//! `workflow.agents.*` keys (phase 15 unit 01, acceptance 10).

use crate::config_common;

use config_common::Env;
use serde_json::{Value, json};
use teff_core::config::{self, AgentsCfg, DEFAULT_WORKFLOW_JSON, Target, Workflow, rules, write_defaults};

fn set(env: &Env, key: &str, value: &str) -> config::Result<std::path::PathBuf> {
    config::set(&env.home, &env.project, key, value, Target::Global)
}

#[test]
fn defaults_match_the_spec_and_the_defaults_json_round_trips() {
    let cfg = Workflow::default().agents;
    assert_eq!(
        cfg,
        AgentsCfg {
            message_timeout_s: 120,
            max_messages_per_agent: 12,
            max_deviations_per_agent: 6,
            deviation_judge: true,
            deviation_auto_allow: "remote".into(),
            audit: true,
            digest_max: 5,
        }
    );
    let parsed: Workflow = serde_json::from_str(DEFAULT_WORKFLOW_JSON).unwrap();
    assert_eq!(parsed.agents, cfg);
    let written: Value = serde_json::from_str(DEFAULT_WORKFLOW_JSON).unwrap();
    assert_eq!(written["agents"], serde_json::to_value(&cfg).unwrap());
    let partial: Workflow = serde_json::from_value(json!({"agents": {"digest_max": 9}})).unwrap();
    assert_eq!(partial.agents, AgentsCfg { digest_max: 9, ..AgentsCfg::default() });
}

#[test]
fn rule_rows_accept_and_reject_as_listed() {
    let ok = |key: &str, v: Value| rules::check(&format!("workflow.agents.{key}"), &v).is_ok();
    for (key, low, high) in [
        ("message_timeout_s", 0, 3600),
        ("max_messages_per_agent", 1, 100),
        ("max_deviations_per_agent", 0, 50),
        ("digest_max", 1, 20),
    ] {
        assert!(ok(key, json!(low)) && ok(key, json!(high)), "{key} bounds");
        assert!(!ok(key, json!(low - 1)) && !ok(key, json!(high + 1)), "{key} outside");
        assert!(!ok(key, json!("many")) && !ok(key, json!(1.5)), "{key} type");
    }
    for key in ["deviation_judge", "audit"] {
        assert!(ok(key, json!(true)) && ok(key, json!(false)), "{key}");
        assert!(!ok(key, json!("yes")) && !ok(key, json!(1)), "{key} type");
    }
    for value in ["remote", "any", "never"] {
        assert!(ok("deviation_auto_allow", json!(value)), "{value}");
    }
    assert!(!ok("deviation_auto_allow", json!(true)));
}

#[test]
fn a_bad_auto_allow_is_rejected_with_the_allowed_list() {
    let err = rules::check("workflow.agents.deviation_auto_allow", &json!("x")).unwrap_err();
    assert!(err.contains("remote") && err.contains("any") && err.contains("never"), "{err}");

    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let before = std::fs::read_to_string(env.home.workflow_json()).unwrap();
    let refused = set(&env, "workflow.agents.deviation_auto_allow", "x").unwrap_err().to_string();
    assert!(refused.contains("remote") && refused.contains("any") && refused.contains("never"), "{refused}");
    assert_eq!(std::fs::read_to_string(env.home.workflow_json()).unwrap(), before, "a refused value writes nothing");
}

#[test]
fn set_writes_the_keys_and_load_reads_them_back_without_warnings() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let (loaded, _) = env.load();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.workflow.agents, AgentsCfg::default());

    set(&env, "workflow.agents.message_timeout_s", "30").unwrap();
    set(&env, "workflow.agents.deviation_auto_allow", "never").unwrap();
    set(&env, "workflow.agents.audit", "false").unwrap();
    set(&env, "workflow.agents.digest_max", "3").unwrap();
    assert!(set(&env, "workflow.agents.max_messages_per_agent", "0").is_err());
    assert!(set(&env, "workflow.agents.digest_max", "21").is_err());
    let (loaded, _) = env.load();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(
        loaded.workflow.agents,
        AgentsCfg {
            message_timeout_s: 30,
            deviation_auto_allow: "never".into(),
            audit: false,
            digest_max: 3,
            ..AgentsCfg::default()
        }
    );
}
