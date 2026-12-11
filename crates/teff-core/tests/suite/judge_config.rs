//! `judge.*` keys and `roles.judge` (phase 12 unit 01).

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
    let judge = Config::default().judge;
    assert_eq!(judge.mode, JudgeMode::Auto);
    assert!(!judge.any_consent() && judge.redact.is_empty());
    assert_eq!((judge.timeout_ms, judge.cooldown_s, judge.context_tokens), (2000, 60, 1500));

    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let (s, _) = env.load();
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.config, Config::default());

    for mode in ["auto", "remote", "off"] {
        set(&env, "judge.mode", mode).unwrap();
    }
    let err = rules::check("judge.mode", &json!("bogus")).unwrap_err();
    assert!(err.contains("auto") && err.contains("remote") && err.contains("off"), "{err}");
    let before = std::fs::read_to_string(env.home.config_toml()).unwrap();
    assert!(set(&env, "judge.mode", "bogus").is_err());
    assert_eq!(std::fs::read_to_string(env.home.config_toml()).unwrap(), before);

    set(&env, "judge.consent.google", "true").unwrap();
    set(&env, "judge.consent.jev", "true").unwrap();
    set(&env, "judge.timeout_ms", "9000").unwrap();
    let (s, _) = env.load();
    assert_eq!(s.config.judge.mode, JudgeMode::Off);
    assert!(s.config.judge.consent.google && s.config.judge.consent.jev);
    assert_eq!(s.config.judge.timeout_ms, 9000);
    for (key, bad) in [
        ("judge.timeout_ms", 100),
        ("judge.timeout_ms", 40_000),
        ("judge.cooldown_s", 4000),
        ("judge.context_tokens", 100),
        ("judge.context_tokens", 5000),
    ] {
        assert!(rules::check(key, &json!(bad)).is_err(), "{key} {bad}");
    }
    assert!(rules::check("judge.cooldown_s", &json!(0)).is_ok());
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
