mod support;

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_provider::Secret;
use teff_provider::catalogue::Catalogue;
use teff_provider::decisions::{
    DecisionProviders, DecisionsClient, DecisionsData, Family, cached_model_ids, probe, resolve_url,
};
use teff_provider::{ProviderEntry, Registry};

const PROBE: &str = include_str!("fixtures/decisions/probe.json");

fn jev_path(id: &str) -> Option<String> {
    DecisionProviders::default().provider(id)?.paths.get(&Family::Jev).cloned()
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
fn a_table_path_and_the_provider_path_fallback_give_the_same_url() {
    let data = DecisionsData::default();
    for (id, base, expected) in [
        ("openrouter", "https://openrouter.ai/api/v1", "https://openrouter.ai/api/alpha/decisions"),
        ("vercel", "https://ai-gateway.vercel.sh/v1", "https://ai-gateway.vercel.sh/typesafe/v1/systemone"),
        ("typesafe", "https://api.typesafe.ai", "https://api.typesafe.ai/v1/systemone"),
    ] {
        let path = jev_path(id);
        assert!(path.is_some(), "{id}");
        assert_eq!(resolve_url(base, path.as_deref(), &data, id), expected);
        assert_eq!(resolve_url(base, None, &data, id), expected, "{id}");
    }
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
    for (id, model) in [("openrouter", "typesafe/jev-1.14"), ("vercel", "typesafe-ai/jev"), ("typesafe", "jev-latest")] {
        let path = jev_path(id).unwrap();
        let server = Server::start(vec![Reply::status(200, PROBE)]).await;
        let entry = entry(id, &server.base);
        let url = resolve_url(&entry.base_url, Some(&path), &data, &entry.id);
        let client = DecisionsClient::new(Duration::from_secs(5)).unwrap();
        let report = probe(&client, &entry, Some(&Secret::new("probe-secret")), model, &url).await;
        assert!(report.ok, "{id}: {:?}", report.error);
        let seen = server.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, path);
        assert_eq!(seen[0].header("authorization"), Some("Bearer probe-secret"));
        assert_eq!(seen[0].json()["model"], model);
    }
}
