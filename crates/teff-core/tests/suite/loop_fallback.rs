//! `teff_provider::fallback` with injected time, and the config-to-provider translation.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use teff_core::config::{Config, Provider, WireFormat};
use teff_core::providers::{parse_window, provider_settings, registry, windows};
use teff_provider::ProviderError;
use teff_provider::catalogue::Price;
use teff_provider::fallback::{Exhausted, Fallback, ModelKey};
use teff_provider::ModelSettings;

fn key(p: &str, m: &str) -> ModelKey {
    ModelKey {
        provider: p.into(),
        model: m.into(),
    }
}

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
}

fn limited(reset: Option<SystemTime>) -> ProviderError {
    ProviderError::RateLimited { reset }
}

fn list() -> Vec<ModelKey> {
    vec![key("a", "m1"), key("b", "m2"), key("a", "m3")]
}

#[test]
fn loop_fallback_exhaustion_is_per_provider() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("exhausted.json");
    let mut f = Fallback::new_at(list(), file, HashMap::new(), t(0));
    assert_eq!(f.current(t(0)).unwrap(), &key("a", "m1"));
    f.report(&key("a", "m1"), &limited(Some(t(100))), t(0));
    assert_eq!(f.current(t(1)).unwrap(), &key("b", "m2"), "a/m3 is skipped too");
    f.report(&key("b", "m2"), &ProviderError::QuotaExhausted { reset: Some(t(50)) }, t(1));
    assert_eq!(f.current(t(2)), Err(Exhausted { until: t(50) }), "the earliest reset");
    assert_eq!(f.current(t(60)).unwrap(), &key("b", "m2"));
    assert_eq!(f.current(t(101)).unwrap(), &key("a", "m1"));
}

#[test]
fn loop_fallback_reset_then_window_then_sixty_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let windows = HashMap::from([("a".to_string(), Duration::from_secs(5 * 3600))]);
    let mut f = Fallback::new_at(list(), dir.path().join("e.json"), windows, t(0));
    f.report(&key("a", "m1"), &limited(None), t(0));
    assert_eq!(f.exhausted_until("a", t(0)), Some(t(5 * 3600)), "the plan window");
    f.report(&key("b", "m2"), &limited(None), t(10));
    assert_eq!(f.exhausted_until("b", t(10)), Some(t(70)), "60 seconds");
    f.report(&key("b", "m2"), &limited(Some(t(5))), t(100));
    assert_eq!(f.exhausted_until("b", t(100)), Some(t(160)), "a reset in the past is ignored");
    f.report(&key("b", "m2"), &ProviderError::Auth, t(200));
    assert_eq!(f.exhausted_until("b", t(200)), None, "other errors change nothing");
}

#[test]
fn loop_fallback_state_persists_and_expired_entries_drop_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache").join("exhausted.json");
    let mut f = Fallback::new_at(list(), file.clone(), HashMap::new(), t(0));
    f.report(&key("a", "m1"), &limited(Some(t(100))), t(0));

    let again = Fallback::new_at(list(), file.clone(), HashMap::new(), t(10));
    assert_eq!(again.current(t(10)).unwrap(), &key("b", "m2"), "a restart honours it");
    let later = Fallback::new_at(list(), file.clone(), HashMap::new(), t(500));
    assert_eq!(later.current(t(500)).unwrap(), &key("a", "m1"), "expired entries are dropped");
    assert!(later.exhausted_until("a", t(500)).is_none());
}

#[test]
fn loop_fallback_instances_merge_through_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("e.json");
    let mut x = Fallback::new_at(list(), file.clone(), HashMap::new(), t(0));
    let mut y = Fallback::new_at(list(), file.clone(), HashMap::new(), t(0));
    x.report(&key("a", "m1"), &limited(Some(t(100))), t(0));
    y.report(&key("b", "m2"), &limited(Some(t(200))), t(0));
    let z = Fallback::new_at(list(), file, HashMap::new(), t(1));
    assert_eq!(z.current(t(1)), Err(Exhausted { until: t(100) }));
}

#[test]
fn loop_providers_translate_config() {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "openrouter".into(),
        Provider {
            key_env: Some("MY_KEY".into()),
            window: Some("1h30m".into()),
            models: [(
                "anthropic/claude-sonnet-4.6".to_string(),
                ModelSettings {
                    image_input: None,
                    price: Some(Price {
                        input: 1.0,
                        output: 2.0,
                        cache_read: Some(0.1),
                        cache_write: None,
                    }),
                    context: Some(777),
                },
            )]
            .into(),
            ..Default::default()
        },
    );
    cfg.providers.insert(
        "mine".into(),
        Provider {
            base_url: Some("https://example.test/v1/".into()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        },
    );
    let settings = provider_settings(&cfg);
    let or = &settings["openrouter"];
    assert_eq!(or.key_env.as_deref(), Some("MY_KEY"));
    let m = &or.models["anthropic/claude-sonnet-4.6"];
    assert_eq!(m.context, Some(777));
    let price = m.price.unwrap();
    assert_eq!((price.input, price.output, price.cache_read), (1.0, 2.0, Some(0.1)));

    let reg = registry(&cfg, teff_provider::catalogue::embedded()).unwrap();
    assert_eq!(reg.provider("mine").unwrap().base_url, "https://example.test/v1");
    assert_eq!(reg.model("openrouter", "anthropic/claude-sonnet-4.6").unwrap().context, 777);
    assert_eq!(windows(&cfg)["openrouter"], Duration::from_secs(5400));
}

#[test]
fn loop_providers_custom_without_base_url_or_format_is_a_config_error() {
    let mut cfg = Config::default();
    cfg.providers.insert("nowhere".into(), Provider::default());
    assert!(registry(&cfg, teff_provider::catalogue::embedded()).is_err());
    cfg.providers.insert(
        "nowhere".into(),
        Provider {
            base_url: Some("https://x.test".into()),
            ..Default::default()
        },
    );
    assert!(registry(&cfg, teff_provider::catalogue::embedded()).is_err(), "format is needed too");
}

#[test]
fn loop_providers_window_text() {
    assert_eq!(parse_window("5h"), Some(Duration::from_secs(18_000)));
    assert_eq!(parse_window("1d"), Some(Duration::from_secs(86_400)));
    assert_eq!(parse_window("90s"), Some(Duration::from_secs(90)));
    assert_eq!(parse_window("soon"), None);
    assert_eq!(parse_window("5"), None);
    assert_eq!(parse_window(""), None);
}
