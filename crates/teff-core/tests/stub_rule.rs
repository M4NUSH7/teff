use teff_core::config::{Config, DEFAULT_CONFIG_TOML};
use teff_core::lifecycle::stubs::{StubCfg, rule_stale};

#[test]
fn stub_rule_requires_both_strict_thresholds() {
    let cfg = StubCfg::default();
    assert_eq!((cfg.after_turns, cfg.min_len), (10, 1000));
    for (age, len, stale) in [
        (0, 1001, false),
        (9, 1001, false),
        (10, 1001, false),
        (11, 1000, false),
        (11, 1001, true),
        (u32::MAX, 0, false),
        (u32::MAX, usize::MAX, true),
    ] {
        assert_eq!(rule_stale(age, len, &cfg), stale, "age={age}, len={len}");
    }
}

#[test]
fn stub_rule_uses_the_configured_turn_threshold() {
    let defaults: Config = toml::from_str(DEFAULT_CONFIG_TOML).unwrap();
    assert_eq!(defaults.context.stub_after_turns, 10);
    for after_turns in [2, 10, 100] {
        let config: Config =
            toml::from_str(&format!("[context]\nstub_after_turns={after_turns}\n")).unwrap();
        let cfg = StubCfg {
            after_turns: config.context.stub_after_turns,
            ..StubCfg::default()
        };
        assert!(!rule_stale(after_turns, 1001, &cfg));
        assert!(rule_stale(after_turns + 1, 1001, &cfg));
        assert!(!rule_stale(after_turns + 1, 1000, &cfg));
    }
}
