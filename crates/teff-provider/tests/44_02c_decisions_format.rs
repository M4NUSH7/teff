use std::collections::BTreeMap;

use serde_json::json;
use teff_provider::cache::{self, CacheMode};
use teff_provider::catalogue;
use teff_provider::decisions::{DecisionsData, resolve_url};
use teff_provider::probe::format_name;
use teff_provider::provider::{Capabilities, ModelEntry, is_decisions};
use teff_provider::{ProviderError, ProviderSettings, Registry, WireFormat, wire};

fn custom_settings() -> ProviderSettings {
    serde_json::from_value(json!({"base_url": "http://127.0.0.1:1/x", "format": "decisions"})).unwrap()
}

fn model(format: WireFormat) -> ModelEntry {
    ModelEntry {
        id: "m".into(),
        format,
        base_url: None,
        context: 1000,
        max_output: 100,
        price: None,
        caps: Capabilities::default(),
    }
}

#[test]
fn format_parses_from_settings() {
    assert_eq!(custom_settings().format, Some(WireFormat::Decisions));
    let chat: ProviderSettings =
        serde_json::from_value(json!({"base_url": "http://127.0.0.1:1/x", "format": "chat_completions"})).unwrap();
    assert_eq!(chat.format, Some(WireFormat::ChatCompletions));
}

#[test]
fn registry_builds_a_decisions_provider() {
    let settings = BTreeMap::from([("custom".to_string(), custom_settings())]);
    let registry = Registry::from_catalogue(catalogue::embedded(), &settings).unwrap();
    let entry = registry.provider("custom").expect("the custom provider is built");
    assert!(is_decisions(entry));
    assert_eq!(entry.format, WireFormat::Decisions);
    assert!(entry.models.is_empty());
    assert!(!is_decisions(registry.provider("openrouter").unwrap()));
}

#[test]
fn connect_refuses_a_decisions_model() {
    let settings = BTreeMap::from([("custom".to_string(), custom_settings())]);
    let registry = Registry::from_catalogue(catalogue::embedded(), &settings).unwrap();
    let entry = registry.provider("custom").unwrap();
    let Err(error) = wire::connect(entry, &model(WireFormat::Decisions), None) else {
        panic!("a decisions model has no chat adapter")
    };
    assert_eq!(
        error,
        ProviderError::BadRequest { message: "a decisions provider serves typed decisions only".into() }
    );
}

#[test]
fn cache_mode_and_format_name() {
    assert_eq!(cache::mode_for(&model(WireFormat::Decisions), false), CacheMode::None);
    assert_eq!(format_name(WireFormat::Decisions), "decisions");
}

#[test]
fn decisions_url_defaults() {
    let url = resolve_url("http://h/v1", None, &DecisionsData::default(), "custom");
    assert!(url.ends_with("/v1/systemone"), "{url}");
}

#[test]
fn existing_formats_unchanged() {
    assert_eq!(format_name(WireFormat::ChatCompletions), "chat_completions");
    assert_eq!(format_name(WireFormat::Responses), "responses");
    assert_eq!(format_name(WireFormat::Messages), "messages");
    assert_eq!(format_name(WireFormat::Gemini), "gemini");
}
