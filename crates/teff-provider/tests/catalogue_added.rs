//! `catalogue/added.json` is merged into every snapshot; the catalogue decides default or custom.

use serde_json::json;
use teff_provider::catalogue::{self, Catalogue};

fn raw(with_vercel: bool) -> serde_json::Value {
    let mut raw = json!({"gw": {"id": "gw", "name": "Gateway", "npm": "@ai-sdk/openai-compatible",
        "api": "https://gw.example/v1", "env": ["GW_KEY"],
        "models": {"a": {"id": "a", "limit": {"context": 10, "output": 1}}}}});
    if with_vercel {
        raw["vercel"] = json!({"id": "vercel", "name": "Source Vercel", "npm": "@ai-sdk/openai-compatible",
            "api": "https://source.example/v1", "env": ["SRC_KEY"],
            "models": {"m": {"id": "m", "limit": {"context": 10, "output": 1}}}});
    }
    raw
}

#[test]
fn a_source_without_vercel_gets_it_from_the_added_file() {
    let (cat, report) = catalogue::filter(&raw(false)).unwrap();
    let vercel = cat.provider("vercel").expect("added entry merged");
    assert_eq!(vercel.name, "Vercel AI Gateway");
    assert_eq!(vercel.key_env, ["AI_GATEWAY_API_KEY"]);
    assert!(cat.provider("typesafe").is_some());
    assert_eq!(report.kept_providers, 1, "the report counts the source's providers");
    let ids: Vec<_> = cat.providers.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["cloudflare-ai-gateway", "gw", "typesafe", "vercel"], "providers stay sorted by id");
}

#[test]
fn a_source_with_vercel_keeps_its_own_entry() {
    let (cat, _) = catalogue::filter(&raw(true)).unwrap();
    assert_eq!(cat.providers.iter().filter(|p| p.id == "vercel").count(), 1);
    let vercel = cat.provider("vercel").unwrap();
    assert_eq!(vercel.name, "Source Vercel");
    assert_eq!(vercel.base_url, "https://source.example/v1");
}

#[test]
fn the_gateway_package_maps_to_chat_completions() {
    let raw = json!({"vercel": {"id": "vercel", "name": "Vercel", "npm": "@ai-sdk/gateway", "env": ["AI_GATEWAY_API_KEY"],
        "models": {"m": {"id": "m", "limit": {"context": 10, "output": 1}}}}});
    let (cat, report) = catalogue::filter(&raw).unwrap();
    assert!(report.dropped_providers.is_empty(), "{:?}", report.dropped_providers);
    assert_eq!(cat.provider("vercel").unwrap().base_url, "https://ai-gateway.vercel.sh/v1");
}

#[test]
fn the_jev_rows_are_judge_capable() {
    for (id, model) in [("typesafe", "jev-latest"), ("vercel", "typesafe-ai/jev")] {
        let row = catalogue::embedded().provider(id).unwrap().model(model).unwrap();
        assert!(teff_provider::decisions::judge_capable(row, None, None), "{id}/{model}");
        assert_eq!(row.output_modalities, ["decisions"]);
    }
}

#[test]
fn is_default_follows_the_catalogue_alone() {
    let cat = catalogue::embedded();
    assert!(cat.is_default("openrouter") && cat.is_default("vercel") && cat.is_default("typesafe"));
    assert!(!cat.is_default("my-own-gateway"));
    let empty = Catalogue { source: String::new(), providers: Vec::new() };
    assert!(!empty.is_default("openrouter"));
}
