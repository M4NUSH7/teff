//! Keys removed with the former local tier: unknown keys now, reported and never read.

use crate::config_common;

use config_common::Env;
use teff_core::config::{self, Config, leaves, rules};

const REMOVED: [&str; 4] = ["local.laya", "local.laya_abstain", "local.threads", "plan.laya_wait_ms"];

#[test]
fn a_removed_key_loads_as_unknown_and_changes_nothing_even_with_a_bad_value() {
    for (text, warning) in [
        ("local.laya = \"turbo\"\n", "unknown key local"),
        ("local.laya_abstain = [0.9, 0.1]\n", "unknown key local"),
        ("local.threads = -5\n", "unknown key local"),
        ("[plan]\nlaya_wait_ms = 99999\n", "unknown key plan.laya_wait_ms"),
    ] {
        let env = Env::new();
        env.write_home("config.toml", text);
        let (s, _) = env.try_load().unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(s.config, Config::default(), "{text}");
        assert!(s.warnings.iter().any(|w| w.starts_with(warning)), "{text}: {:?}", s.warnings);
        assert!(!s.warnings.iter().any(|w| w.contains("deprecated")), "{text}: {:?}", s.warnings);
    }
}

#[test]
fn removed_keys_have_no_rule_no_default_line_and_no_leaf() {
    let defaults: toml::Table = config::DEFAULT_CONFIG_TOML.parse().unwrap();
    for key in REMOVED {
        assert!(rules::rule(key).is_none(), "{key} still has a rule");
        let (table, name) = key.split_once('.').unwrap();
        assert!(defaults.get(table).and_then(|t| t.get(name)).is_none(), "{key} is still in the defaults");
    }
    let env = Env::new();
    env.write_home("config.toml", "local.threads = 4\n[plan]\nlaya_wait_ms = 500\n");
    let (s, sources) = env.load();
    let keys: Vec<String> = leaves(&s, &sources).into_iter().map(|l| l.key).collect();
    for key in REMOVED {
        assert!(!keys.iter().any(|k| k == key), "{key} is still a leaf");
    }
    assert!(keys.iter().any(|k| k == "judge.mode"));
    assert!(keys.iter().any(|k| k == "plan.judge_wait_ms"));
}
