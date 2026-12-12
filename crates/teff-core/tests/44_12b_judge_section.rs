#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::collections::BTreeSet;
use std::path::Path;

use config_common::Env;
use serde_json::json;
use teff_core::config::schema::{Registry, presets};
use teff_core::config::{Config, JudgeConfig, JudgeConsent, SourceBand, rules};
use teff_core::gate::view::judge::{StoredTier, overview_line, section};
use teff_core::judge_transport::Source;
use teff_gate::ask::{JudgeStatus, TierCount, Use};
use teff_gate::judge::{JudgeMode, Tier};

const JUDGE_KEYS: [&str; 18] = [
    "judge.mode",
    "judge.source",
    "judge.jev_gateway",
    "judge.consent.google",
    "judge.consent.jev",
    "judge.redact",
    "judge.timeout_ms",
    "judge.batch_timeout_ms",
    "judge.cooldown_s",
    "judge.concurrency",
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
    assert_eq!((judge.source.as_str(), judge.jev_gateway.as_str()), ("auto", "auto"));
    assert_eq!((judge.concurrency, judge.timeout_ms, judge.batch_timeout_ms), (8, 2000, 10_000));
    assert_eq!((judge.cooldown_s, judge.context_tokens), (60, 1500));
    assert_eq!((judge.unsure_low, judge.unsure_high), (0.30, 0.90));
    assert!(judge.cascade);
    assert_eq!(judge.consent, JudgeConsent { google: false, jev: false });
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
fn old_local_table_is_reported_not_read() {
    let env = Env::new();
    env.write_home("config.toml", "[local]\njudge = \"off\"\n");
    let (settings, _) = env.load();
    assert!(
        settings.warnings.iter().any(|w| w.starts_with("unknown key local")),
        "no unknown-key warning: {:?}",
        settings.warnings
    );
    assert_eq!(settings.config.judge.mode, JudgeMode::Auto);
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

#[test]
fn accessors() {
    let none = JudgeConfig::default();
    assert!(!none.any_consent());
    assert!(!none.consent_for(Source::Google) && !none.consent_for(Source::Jev));

    let mut google = JudgeConfig::default();
    google.consent.google = true;
    assert!(google.any_consent());
    assert!(google.consent_for(Source::Google) && !google.consent_for(Source::Jev));

    let mut jev = JudgeConfig::default();
    jev.consent.jev = true;
    assert!(jev.any_consent());
    assert!(!jev.consent_for(Source::Google) && jev.consent_for(Source::Jev));

    let mut banded = JudgeConfig {
        google: Some(SourceBand { unsure_low: Some(0.2), unsure_high: Some(0.8) }),
        jev: Some(SourceBand { unsure_low: Some(0.1), unsure_high: None }),
        ..Default::default()
    };
    assert_eq!(banded.band_for(Source::Google), (0.2, 0.8));
    assert_eq!(banded.band_for(Source::Jev), (0.30, 0.90), "one bound is not a band");
    assert_eq!(none.band_for(Source::Google), (0.30, 0.90));
    banded.unsure_low = 0.25;
    banded.unsure_high = 0.95;
    assert_eq!(banded.band_for(Source::Jev), (0.25, 0.95));
}

fn status(mode: JudgeMode, tiers: Vec<Tier>, remote: bool) -> JudgeStatus {
    JudgeStatus { mode, tiers, remote: remote.then(|| ("mock".into(), "judge-model".into())), leaves_machine: remote }
}

#[test]
fn view_prints_no_laya() {
    let scripted_only = status(JudgeMode::Auto, vec![Tier::Scripted], false);
    let consented = status(JudgeMode::Auto, vec![Tier::Remote, Tier::Scripted], true);
    let remote_only = status(JudgeMode::Auto, vec![Tier::Remote], true);
    let off = status(JudgeMode::Off, vec![], false);
    let live = [(Use::NeedsPlan, TierCount { remote: 3, scripted: 2, fallback: 1, remote_unknown: 1, scripted_unknown: 1 })];
    let cases = [(&scripted_only, false), (&consented, true), (&remote_only, true), (&off, false)];
    for (state, consent) in cases {
        let mut text = vec![overview_line(state, consent)];
        text.extend(section(state, &live, &[], 0, consent));
        for line in text {
            assert!(!line.to_lowercase().contains("laya"), "{line}");
        }
    }

    assert_eq!(overview_line(&scripted_only, false), "judge   scripted answers only   nothing leaves this machine");
    assert_eq!(overview_line(&consented, true), "judge   auto: remote mock/judge-model   cards leave this machine");
    assert_eq!(overview_line(&remote_only, true), "judge   auto: remote mock/judge-model   cards leave this machine");
    assert_eq!(overview_line(&off, false), "judge   no judge: rules and fallbacks   nothing leaves this machine");

    let scripted = section(&scripted_only, &[], &[], 0, false);
    assert_eq!(scripted[1], "tiers  scripted (no model)  then use fallback; nothing leaves this machine");
    assert!(scripted.iter().any(|l| l.contains("scripted")));
    let remote = section(&consented, &[], &[], 0, true);
    assert_eq!(remote[1], "tiers  remote mock/judge-model (cards leave this machine)  then use fallback");
    let header = "use  questions  remote  scripted  fallback  remote unknown  scripted unknown";
    assert_eq!(remote[3], header);
    assert_eq!(section(&off, &[], &[], 0, false)[1], "tiers  no judge: rules and fallbacks; nothing leaves this machine");
}

#[test]
fn stored_laya_rows_count_as_scripted() {
    let stored = [StoredTier { use_no: 1, judge: "laya".into(), questions: 5, unknown: 2 }];
    let lines = section(&status(JudgeMode::Auto, vec![Tier::Scripted], false), &[], &stored, 0, false);
    let last = lines.last().unwrap();
    let cells: Vec<&str> = last.split_whitespace().collect();
    assert_eq!(cells, ["1", "5", "0", "5", "0", "-", "40%"], "{last}");
    let header = "use  questions  remote  scripted  fallback  remote unknown  scripted unknown";
    assert_eq!(lines.iter().filter(|l| l.as_str() == header).count(), 2, "{lines:?}");
}

fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_config_local_left_in_sources() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "tests"] {
        rust_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 100, "found only {} files", files.len());
    let needles = ["config.local", ".local.judge", "[local]", "local.judge"];
    let mut hits: Vec<String> = Vec::new();
    for file in files {
        // The 49 frozen tests and the renamed-key table name the old table on purpose.
        if file.file_name().is_some_and(|n| n == "44_12b_judge_section.rs" || n == "renamed.rs" || n.to_string_lossy().starts_with("49_")) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for needle in needles {
            let count = text.matches(needle).count();
            if count > 0 {
                hits.push(format!("{} x{count} {needle}", file.strip_prefix(root).unwrap().display()));
            }
        }
    }
    assert!(hits.is_empty(), "{} stale references, first: {:?}", hits.len(), &hits[..hits.len().min(8)]);
}
