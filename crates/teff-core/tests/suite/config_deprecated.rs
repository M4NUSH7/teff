//! Removed Laya keys: read, ignored, one warning per key per file, never a load error (23/01).

use crate::config_common;

use config_common::Env;
use teff_core::config::{self, Config, leaves, rules};
use teff_gate::judge::JudgeMode;

const REMOVED: [(&str, &str, &str); 4] = [
    ("local.laya", "[local]\nlaya = \"auto\"\n", "auto"),
    ("local.laya_abstain", "[local]\nlaya_abstain = [0.3, 0.7]\n", "[0.3,0.7]"),
    ("local.threads", "[local]\nthreads = 4\n", "4"),
    ("plan.laya_wait_ms", "[plan]\nlaya_wait_ms = 500\n", "500"),
];

fn home_file(env: &Env) -> String {
    env.home.root().join("config.toml").components().collect::<std::path::PathBuf>().display().to_string()
}

fn project_file(env: &Env) -> String {
    env.root().join(".teff").join("config.toml").components().collect::<std::path::PathBuf>().display().to_string()
}

fn notice(key: &str, file: &str) -> String {
    format!("{key} in {file} is deprecated and ignored (removed in 0.2.0)")
}

#[test]
fn each_removed_key_loads_and_warns_once_naming_the_key_the_file_and_the_release() {
    for (key, text, _) in REMOVED {
        let env = Env::new();
        env.write_home("config.toml", text);
        let (s, _) = env.load();
        let want = notice(key, &home_file(&env));
        assert_eq!(s.warnings.iter().filter(|w| **w == want).count(), 1, "{key}: {:?}", s.warnings);
        assert!(!s.warnings.iter().any(|w| w.contains("unknown key")), "{key}: {:?}", s.warnings);
        assert_eq!(s.config, Config::default(), "{key} must change nothing");
    }
}

#[test]
fn all_four_together_warn_once_each_and_a_second_file_warns_for_itself() {
    let env = Env::new();
    env.write_home(
        "config.toml",
        "[local]\nlaya = \"off\"\nlaya_abstain = [0.2, 0.8]\nthreads = 2\n[plan]\nlaya_wait_ms = 100\n",
    );
    env.write_project(".teff/config.toml", "[local]\nthreads = 3\n");
    let (s, _) = env.load();
    for (key, ..) in REMOVED {
        let in_home = s.warnings.iter().filter(|w| **w == notice(key, &home_file(&env))).count();
        assert_eq!(in_home, 1, "{key}: {:?}", s.warnings);
    }
    let in_project = s.warnings.iter().filter(|w| **w == notice("local.threads", &project_file(&env))).count();
    assert_eq!(in_project, 1, "{:?}", s.warnings);
    assert_eq!(s.warnings.iter().filter(|w| w.contains("deprecated")).count(), 5, "{:?}", s.warnings);
}

#[test]
fn a_removed_key_with_a_bad_value_is_still_not_an_error() {
    // laya_abstain = [0.9, 0.1] used to fail the load; it is ignored now.
    for text in [
        "[local]\nlaya_abstain = [0.9, 0.1]\n",
        "[local]\nlaya = \"turbo\"\n",
        "[local]\nthreads = -5\n",
        "[plan]\nlaya_wait_ms = 99999\n",
    ] {
        let env = Env::new();
        env.write_home("config.toml", text);
        let (s, _) = env.try_load().unwrap_or_else(|e| panic!("{text}: {e:?}"));
        assert_eq!(s.config, Config::default(), "{text}");
        assert!(s.warnings.iter().any(|w| w.contains("deprecated and ignored")), "{text}: {:?}", s.warnings);
    }
}

#[test]
fn the_old_judge_value_laya_reads_as_auto_with_a_warning() {
    let env = Env::new();
    env.write_home("config.toml", "[local]\njudge = \"laya\"\n");
    let (s, _) = env.load();
    assert_eq!(s.config.local.judge, JudgeMode::Auto);
    let hits: Vec<_> = s.warnings.iter().filter(|w| w.contains("local.judge = \"laya\"")).collect();
    assert_eq!(hits.len(), 1, "{:?}", s.warnings);
    assert!(hits[0].contains(&home_file(&env)) && hits[0].contains("\"auto\"") && hits[0].contains("0.2.0"), "{}", hits[0]);
    let parsed: Config = toml::from_str("[local]\njudge = \"laya\"\n").unwrap();
    assert_eq!(parsed.local.judge, JudgeMode::Auto);
}

#[test]
fn removed_keys_have_no_rule_no_default_line_and_no_leaf() {
    let defaults: toml::Table = config::DEFAULT_CONFIG_TOML.parse().unwrap();
    for (key, ..) in REMOVED {
        assert!(rules::rule(key).is_none(), "{key} still has a rule");
        let (table, name) = key.split_once('.').unwrap();
        assert!(defaults.get(table).and_then(|t| t.get(name)).is_none(), "{key} is still in the defaults");
    }
    let env = Env::new();
    env.write_home("config.toml", "[local]
laya = \"auto\"
laya_abstain = [0.3, 0.7]
threads = 4
[plan]
laya_wait_ms = 500
");
    let (s, sources) = env.load();
    let keys: Vec<String> = leaves(&s, &sources).into_iter().map(|l| l.key).collect();
    for (key, ..) in REMOVED {
        assert!(!keys.iter().any(|k| k == key), "{key} is still a leaf");
    }
    assert!(keys.iter().any(|k| k == "local.judge"));
    assert!(keys.iter().any(|k| k == "plan.judge_wait_ms"));
}

#[test]
fn a_really_unknown_key_still_reports_as_unknown() {
    let env = Env::new();
    env.write_home("config.toml", "[local]\nlaya = \"off\"\nlaya_typo = 1\n");
    let (s, _) = env.load();
    assert!(s.warnings.iter().any(|w| w.starts_with("unknown key local.laya_typo")), "{:?}", s.warnings);
    assert!(!s.warnings.iter().any(|w| w.starts_with("unknown key local.laya ")), "{:?}", s.warnings);
}
