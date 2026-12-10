//! `local.judge*` keys and `roles.judge` (phase 12 unit 01).

use crate::config_common;

use config_common::Env;
use serde_json::json;
use teff_core::config::{self, Config, Role, Target, Workflow, rules, write_defaults};
use teff_gate::judge::JudgeMode;

fn set(env: &Env, key: &str, value: &str) -> config::Result<std::path::PathBuf> {
    config::set(&env.home, &env.project, key, value, Target::Global)
}

#[test]
fn judge_keys_default_round_trip_and_reject_bad_values() {
    let local = Config::default().local;
    assert_eq!(local.judge, JudgeMode::Auto);
    assert!(!local.judge_remote_ok && local.judge_redact.is_empty());
    assert_eq!((local.judge_timeout_ms, local.judge_cooldown_s, local.judge_context_tokens), (4000, 60, 1500));

    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let (s, _) = env.load();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.config, Config::default());

    for mode in ["auto", "remote", "laya", "off"] {
        set(&env, "local.judge", mode).unwrap();
    }
    let err = rules::check("local.judge", &json!("bogus")).unwrap_err();
    assert!(err.contains("auto") && err.contains("remote") && err.contains("laya") && err.contains("off"), "{err}");
    let before = std::fs::read_to_string(env.home.config_toml()).unwrap();
    assert!(set(&env, "local.judge", "bogus").is_err());
    assert_eq!(std::fs::read_to_string(env.home.config_toml()).unwrap(), before);

    set(&env, "local.judge_remote_ok", "true").unwrap();
    set(&env, "local.judge_timeout_ms", "9000").unwrap();
    let (s, _) = env.load();
    assert_eq!(s.config.local.judge, JudgeMode::Off);
    assert!(s.config.local.judge_remote_ok);
    assert_eq!(s.config.local.judge_timeout_ms, 9000);
    for (key, bad) in [
        ("local.judge_timeout_ms", 100),
        ("local.judge_timeout_ms", 40_000),
        ("local.judge_cooldown_s", 4000),
        ("local.judge_context_tokens", 100),
        ("local.judge_context_tokens", 5000),
    ] {
        assert!(rules::check(key, &json!(bad)).is_err(), "{key} {bad}");
    }
    assert!(rules::check("local.judge_cooldown_s", &json!(0)).is_ok());
}

#[test]
fn roles_judge_parses_a_list_and_never_falls_back_to_default() {
    let env = Env::new();
    set(&env, "workflow.roles.judge", r#"["a/one", "b/two"]"#).unwrap();
    let (s, _) = env.load();
    assert_eq!(s.workflow.judge_models().len(), 2);
    assert_eq!(s.workflow.judge_models()[1].model, "two");
    assert!(set(&env, "workflow.roles.judge", "nomodel").is_err());

    let env = Env::new();
    set(&env, "workflow.roles.default", "fixture/m").unwrap();
    let (s, _) = env.load();
    assert!(s.workflow.judge_models().is_empty());
    assert_eq!(s.workflow.models_for(Role::Worker).unwrap().len(), 1);
    assert!(Workflow::default().judge_models().is_empty());
}
