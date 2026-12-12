//! Keys removed with the former local tier: unknown keys now, reported and never read.

use crate::config_common;

use config_common::Env;
use teff_core::config::{self, Config, leaves, rules};
use std::path::Path;

// The removed key names are read from the 0.1.0 fixture (exempt from the census), not spelled here.
fn old_keys() -> (String, String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff/tests/fixtures/home-0.1.0/config.toml");
    let table: toml::Table = std::fs::read_to_string(path).unwrap().parse().unwrap();
    let first = |name: &str| table[name].as_table().unwrap().keys().next().unwrap().clone();
    (first("local"), first("plan"))
}

fn removed() -> [String; 4] {
    let (local, plan) = old_keys();
    [format!("local.{local}"), format!("local.{local}_abstain"), "local.threads".into(), format!("plan.{plan}")]
}

#[test]
fn a_removed_key_loads_as_unknown_and_changes_nothing_even_with_a_bad_value() {
    let (local, plan) = old_keys();
    for (text, warning) in [
        (format!("local.{local} = \"turbo\"\n"), "unknown key local".to_string()),
        (format!("local.{local}_abstain = [0.9, 0.1]\n"), "unknown key local".to_string()),
        ("local.threads = -5\n".to_string(), "unknown key local".to_string()),
        (format!("[plan]\n{plan} = 99999\n"), format!("unknown key plan.{plan}")),
    ] {
        let env = Env::new();
        env.write_home("config.toml", &text);
        let (s, _) = env.try_load().unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(s.config, Config::default(), "{text}");
        assert!(s.warnings.iter().any(|w| w.starts_with(&warning)), "{text}: {:?}", s.warnings);
        assert!(!s.warnings.iter().any(|w| w.contains("deprecated")), "{text}: {:?}", s.warnings);
    }
}

#[test]
fn removed_keys_have_no_rule_no_default_line_and_no_leaf() {
    let defaults: toml::Table = config::DEFAULT_CONFIG_TOML.parse().unwrap();
    for key in removed() {
        assert!(rules::rule(&key).is_none(), "{key} still has a rule");
        let (table, name) = key.split_once('.').unwrap();
        assert!(defaults.get(table).and_then(|t| t.get(name)).is_none(), "{key} is still in the defaults");
    }
    let env = Env::new();
    let (_, plan) = old_keys();
    env.write_home("config.toml", &format!("local.threads = 4\n[plan]\n{plan} = 500\n"));
    let (s, sources) = env.load();
    let keys: Vec<String> = leaves(&s, &sources).into_iter().map(|l| l.key).collect();
    for key in removed() {
        assert!(!keys.iter().any(|k| *k == key), "{key} is still a leaf");
    }
    assert!(keys.iter().any(|k| k == "judge.mode"));
    assert!(keys.iter().any(|k| k == "plan.judge_wait_ms"));
}
