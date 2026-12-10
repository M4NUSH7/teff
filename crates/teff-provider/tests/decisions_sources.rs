mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_provider::Secret;
use teff_provider::catalogue::Catalogue;
use teff_provider::decisions::{
    DecisionSource, DecisionsClient, DecisionsData, MAX_SOURCE_CANDIDATES, cached_model_ids,
    probe, resolve_url, source_candidates,
};
use teff_provider::{ProviderEntry, Registry};

const PROBE: &str = include_str!("fixtures/decisions/probe.json");

fn source(provider: &str, model: Option<&str>) -> DecisionSource {
    DecisionSource {
        provider: provider.into(),
        model: model.map(String::from),
        path: None,
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

fn entry(id: &str, base: &str) -> ProviderEntry {
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":id,"name":id,"base_url":base,"key_env":[],"format":"chat_completions","local":true,
        "models":[]
    }]}))
    .unwrap();
    Registry::from_catalogue(&catalogue, &BTreeMap::new())
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

#[test]
fn the_source_table_lists_openrouter_vercel_typesafe_in_that_order() {
    let data = DecisionsData::default();
    let table: Vec<(&str, Option<&str>, Option<&str>)> = data
        .sources
        .iter()
        .map(|s| (s.provider.as_str(), s.model.as_deref(), s.path.as_deref()))
        .collect();
    assert_eq!(
        table,
        [
            ("openrouter", Some("typesafe/jev-1.14"), Some("/api/alpha/decisions")),
            ("vercel", Some("typesafe-ai/jev"), Some("/typesafe/v1/systemone")),
            ("typesafe", Some("jev-latest"), Some("/v1/systemone")),
        ]
    );
    assert_eq!(data.source("vercel").map(|s| s.provider.as_str()), Some("vercel"));
    assert!(data.source("nowhere").is_none());
}

#[test]
fn a_table_path_and_the_provider_path_fallback_give_the_same_url() {
    let data = DecisionsData::default();
    for (id, base, expected) in [
        ("openrouter", "https://openrouter.ai/api/v1", "https://openrouter.ai/api/alpha/decisions"),
        ("vercel", "https://ai-gateway.vercel.sh/v1", "https://ai-gateway.vercel.sh/typesafe/v1/systemone"),
        ("typesafe", "https://api.typesafe.ai", "https://api.typesafe.ai/v1/systemone"),
    ] {
        let path = data.source(id).and_then(|s| s.path.as_deref());
        assert_eq!(resolve_url(base, path, &data, id), expected);
        assert_eq!(resolve_url(base, None, &data, id), expected, "{id}");
    }
}

#[test]
fn a_source_with_a_model_probes_only_that_model() {
    let named = source("typesafe", Some("jev-latest"));
    assert_eq!(
        source_candidates(&named, &ids(&["capable"]), &ids(&["jev-1"])),
        ["jev-latest"]
    );
}

#[test]
fn a_source_without_a_model_takes_capable_models_then_cached_jev_ids_three_at_most() {
    let open = source("vercel", None);
    let cached = ids(&["alpha", "jev-1", "Jev-2", "beta", "typesafe-ai/JEV-3", "jev-4"]);
    assert_eq!(MAX_SOURCE_CANDIDATES, 3);
    assert_eq!(
        source_candidates(&open, &[], &cached),
        ["jev-1", "Jev-2", "typesafe-ai/JEV-3"]
    );
    assert_eq!(
        source_candidates(&open, &ids(&["cap-a"]), &cached),
        ["cap-a", "jev-1", "Jev-2"]
    );
    assert_eq!(
        source_candidates(&open, &ids(&["jev-1"]), &cached),
        ["jev-1", "Jev-2", "typesafe-ai/JEV-3"],
        "an id the provider reports twice is probed once"
    );
    assert!(source_candidates(&open, &[], &ids(&["alpha"])).is_empty());
}

#[test]
fn the_cached_model_list_is_read_from_the_models_folder() {
    let dir = std::env::temp_dir().join(format!("teff-decisions-sources-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let models = dir.join("models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(
        models.join("vercel.json"),
        r#"{"fetched_at":1,"models":["a","jev-1"]}"#,
    )
    .unwrap();
    std::fs::write(models.join("broken.json"), "not json").unwrap();
    assert_eq!(cached_model_ids(&dir, "vercel"), ["a", "jev-1"]);
    assert!(cached_model_ids(&dir, "broken").is_empty());
    assert!(cached_model_ids(&dir, "missing").is_empty());
    assert!(cached_model_ids(&dir, "../models/vercel").is_empty());
    assert!(cached_model_ids(&dir, "").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn each_source_url_receives_a_bearer_probe_it_can_answer() {
    let data = DecisionsData::default();
    for source in &data.sources {
        let server = Server::start(vec![Reply::status(200, PROBE)]).await;
        let entry = entry(&source.provider, &server.base);
        let url = resolve_url(&entry.base_url, source.path.as_deref(), &data, &entry.id);
        let client = DecisionsClient::new(Duration::from_secs(5)).unwrap();
        let model = source.model.as_deref().unwrap();
        let report = probe(&client, &entry, Some(&Secret::new("probe-secret")), model, &url).await;
        assert!(report.ok, "{}: {:?}", source.provider, report.error);
        let seen = server.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, source.path.clone().unwrap());
        assert_eq!(seen[0].header("authorization"), Some("Bearer probe-secret"));
        assert_eq!(seen[0].json()["model"], model);
    }
}
