#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::collections::BTreeSet;

use serde_json::json;
use teff_core::config::schema::{Registry, presets};
use teff_core::config::{Config, rules};
use teff_core::gate::view::judge::{StoredTier, section};
use teff_gate::ask::JudgeStatus;
use teff_gate::judge::{JudgeMode, Tier};

const JUDGE_KEYS: [&str; 17] = [
    "judge.mode",
    "judge.source",
    "judge.provider",
    "judge.redact",
    "judge.timeout_ms",
    "judge.batch_timeout_ms",
    "judge.cooldown_s",
    "judge.concurrency",
    "judge.decide_per_turn",
    "judge.context_tokens",
    "judge.unsure_low",
    "judge.unsure_high",
    "judge.google.unsure_low",
    "judge.google.unsure_high",
    "judge.jev.unsure_low",
    "judge.jev.unsure_high",
    "judge.cascade",
];

#[test]
fn schema_has_the_judge_keys_and_no_local_keys() {
    let paths: Vec<&str> = Registry::shared().all().iter().map(|k| k.path).collect();
    let judge: BTreeSet<&str> = paths.iter().copied().filter(|p| p.starts_with("judge.")).collect();
    assert_eq!(judge, JUDGE_KEYS.iter().copied().collect::<BTreeSet<_>>());
    let local: Vec<&&str> = paths.iter().filter(|p| **p == "local" || p.starts_with("local.")).collect();
    assert!(local.is_empty(), "keys of the removed section: {local:?}");
}

#[test]
fn judge_defaults() {
    let judge = Config::default().judge;
    assert_eq!(judge.mode, JudgeMode::Auto);
    assert_eq!((judge.source.as_str(), judge.provider.as_str()), ("auto", "auto"));
    assert_eq!((judge.concurrency, judge.timeout_ms, judge.batch_timeout_ms), (8, 2000, 10_000));
    assert_eq!((judge.cooldown_s, judge.context_tokens), (60, 1500));
    assert_eq!((judge.unsure_low, judge.unsure_high), (0.30, 0.90));
    assert!(judge.cascade);
    assert!(judge.redact.is_empty());
    assert_eq!((judge.google, judge.jev), (None, None));
    let config = serde_json::to_value(Config::default()).unwrap();
    assert!(config.get("local").is_none(), "Config still has a local section");
}

#[test]
fn laya_value_is_refused() {
    assert!(rules::check("judge.mode", &json!("laya")).is_err());
    assert!(rules::check("judge.mode", &json!("auto")).is_ok());
    assert!(rules::rule("local.judge").is_none());
    assert!(Registry::shared().get("local.judge").is_none());
    assert!(serde_json::from_value::<JudgeMode>(json!("laya")).is_err(), "the serde alias is still there");
    assert_eq!(serde_json::from_value::<JudgeMode>(json!("auto")).unwrap(), JudgeMode::Auto);
}

#[test]
fn presets_use_the_judge_section() {
    assert_eq!(presets::names().len(), 5);
    for name in presets::names() {
        let preset = presets::load(name).unwrap_or_else(|e| panic!("{name}: {e}"));
        let text = presets::text(name).unwrap();
        assert!(!text.contains("local"), "{name} still names local");
        assert!(!text.contains("judge_remote_ok"), "{name} still sets the old consent line");
        let judge = preset.config.get("judge").and_then(|v| v.as_table()).unwrap_or_else(|| panic!("{name} has no [config.judge]"));
        let want = if name == "strict" { "off" } else { "auto" };
        assert_eq!(judge.get("mode").and_then(|v| v.as_str()), Some(want), "{name}");
        assert!(preset.config.get("local").is_none(), "{name}");
        assert_eq!(preset.validate(Registry::shared()), Vec::<String>::new(), "{name}");
    }
}

fn status(mode: JudgeMode, tiers: Vec<Tier>, remote: bool) -> JudgeStatus {
    JudgeStatus { mode, tiers, remote: remote.then(|| ("mock".into(), "judge-model".into())), leaves_machine: remote }
}

#[test]
fn stored_laya_rows_count_as_scripted() {
    let stored = [StoredTier { use_no: 1, judge: "scripted".into(), questions: 5, unknown: 2 }];
    let lines = section(&status(JudgeMode::Auto, vec![Tier::Scripted], false), &[], &stored, 0);
    let last = lines.last().unwrap();
    let cells: Vec<&str> = last.split_whitespace().collect();
    assert_eq!(cells, ["1", "5", "0", "5", "0", "-", "40%"], "{last}");
    let header = "use  questions  remote  scripted  fallback  remote unknown  scripted unknown";
    assert_eq!(lines.iter().filter(|l| l.as_str() == header).count(), 2, "{lines:?}");
}

