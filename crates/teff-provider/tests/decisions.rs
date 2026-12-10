mod support;

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::{self, Catalogue, CatalogueModel};
use teff_provider::decisions::*;
use teff_provider::probe::{self, CapabilityFile, CapabilityRecord, DecisionsProbe, ProbeOptions};
use teff_provider::{ProviderEntry, ProviderError, ProviderSettings, Registry, Secret, WireFormat};

const REQUEST: &str = include_str!("fixtures/decisions/request.json");
const RESPONSE: &str = include_str!("fixtures/decisions/response.json");
const PROBE: &str = include_str!("fixtures/decisions/probe.json");

fn catalogue(base: &str) -> Catalogue {
    serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"chat_completions","local":true,
        "models":[{"id":"judge","context":8000,"max_output":100,"output_modalities":["decisions"]}]
    }]})).unwrap()
}

fn entry(base: &str) -> ProviderEntry {
    Registry::from_catalogue(&catalogue(base), &BTreeMap::new())
        .unwrap()
        .provider("fixture")
        .unwrap()
        .clone()
}

fn request() -> DecisionsRequest {
    let value: serde_json::Value = serde_json::from_str(REQUEST).unwrap();
    let mut questions = Vec::new();
    for name in ["q0", "q1", "q2"] {
        let q = &value["questions"][name];
        questions.push(WireQuestion {
            name: name.into(),
            kind: serde_json::from_value(q["type"].clone()).unwrap(),
            instructions: q["instructions"].as_str().unwrap().into(),
            criteria: q["criteria"]
                .as_object()
                .map(|c| {
                    c.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap().into()))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    DecisionsRequest {
        model: "judge".into(),
        state: vec![
            ("card".into(), "The change is small.".into()),
            ("context".into(), "project: fixture".into()),
        ],
        questions,
    }
}

#[tokio::test]
async fn ordered_wire_json_and_typed_response_ignore_choice_and_confidence() {
    let server = Server::start(vec![Reply::status(200, RESPONSE)]).await;
    let client = DecisionsClient::new(Duration::from_secs(5)).unwrap();
    let entry = entry(&server.base);
    let url = resolve_url(&entry.base_url, None, &DecisionsData::default(), &entry.id);
    let result = client
        .decide(
            &entry,
            Some(&Secret::new("fixture-secret")),
            &url,
            &request(),
        )
        .await
        .unwrap();
    let received = server.requests();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].body, REQUEST.trim());
    assert_eq!(received[0].path, "/v1/systemone");
    assert_eq!(result.model, "checkpoint");
    assert_eq!(result.answers["q2"], WireAnswer::Noul(0.83));
    let WireAnswer::Labelled(p) = &result.answers["q0"] else {
        panic!("labelled answer")
    };
    assert_eq!(p["2_blue"], 0.8);
    assert_eq!(result.usage.unwrap().cost, Some(0.00001));
    let built = teff_provider::http::post_json(
        &entry,
        Some(&Secret::new("fixture-secret")),
        teff_provider::http::KeyHeader::Bearer,
        &url,
        &serde_json::to_string(&request()).unwrap(),
        None,
        "judge",
        &[],
    )
    .unwrap();
    assert!(!format!("{built:?}").contains("fixture-secret"));
    assert!(!format!("{:?}", request()).contains("fixture-secret"));
}

#[test]
fn the_shipped_data_has_sources_and_an_older_file_loads_without_them() {
    let data = DecisionsData::default();
    let order: Vec<&str> = data.sources.iter().map(|s| s.provider.as_str()).collect();
    assert_eq!(order, ["openrouter", "vercel", "typesafe"]);
    let older: DecisionsData = serde_json::from_value(
        json!({"default_path":"/v1/systemone","providers":{"openrouter":"/api/alpha/decisions"}}),
    )
    .unwrap();
    assert!(older.sources.is_empty());
}

#[test]
fn url_precedence_and_origins() {
    let data: DecisionsData = serde_json::from_value(
        json!({"default_path":"/v1/systemone","providers":{"fixture":"/api/alpha/decisions"}}),
    )
    .unwrap();
    assert_eq!(
        resolve_url("https://host/api/v1", None, &data, "fixture"),
        "https://host/api/alpha/decisions"
    );
    assert_eq!(
        resolve_url("https://host/api/v1", None, &data, "other"),
        "https://host/v1/systemone"
    );
    assert_eq!(
        resolve_url("https://host/api/v1", Some("/custom"), &data, "fixture"),
        "https://host/custom"
    );
    assert_eq!(
        resolve_url(
            "https://host/api/v1",
            Some("https://other/full"),
            &data,
            "fixture"
        ),
        "https://other/full"
    );
}

#[tokio::test]
async fn transport_statuses_are_one_attempt_and_reset_is_preserved() {
    for status in [401, 403, 429, 503] {
        let server = Server::start(vec![
            Reply::status(status, "fixture-secret").header("retry-after", "6000"),
        ])
        .await;
        let entry = entry(&server.base);
        let (result, reset) = DecisionsClient::new(Duration::from_secs(5))
            .unwrap()
            .decide_with_reset(
                &entry,
                None,
                &format!("{}/decisions", server.base),
                &request(),
            )
            .await;
        assert!(reset.unwrap() > SystemTime::now() + Duration::from_secs(5900));
        match status {
            401 | 403 => assert_eq!(result, Err(ProviderError::Auth)),
            429 => assert!(matches!(result, Err(ProviderError::RateLimited { .. }))),
            _ => assert_eq!(result, Err(ProviderError::Server { status })),
        }
        assert!(!format!("{result:?}").contains("fixture-secret"));
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn probe_result_overrides_flags_and_settings() {
    let model = catalogue("http://127.0.0.1:1")
        .providers
        .remove(0)
        .models
        .remove(0);
    let record = |decisions| CapabilityRecord {
        checked_at: 1,
        streaming: false,
        tool_calls: false,
        decisions,
        parallel_tool_calls: None,
        usage_fields: vec![],
        format: WireFormat::ChatCompletions,
        error: None,
    };
    assert!(judge_capable(&model, None, None));
    assert!(judge_capable(&model, Some(&record(Some(true))), None));
    assert!(!judge_capable(&model, Some(&record(Some(false))), None));
    let plain: CatalogueModel =
        serde_json::from_value(json!({"id":"plain","context":0,"max_output":0})).unwrap();
    let settings = ProviderSettings {
        decisions_path: Some("/decisions".into()),
        ..Default::default()
    };
    assert!(!judge_capable(&plain, None, None));
    assert!(judge_capable(&plain, None, Some(&settings)));
    assert!(!judge_capable(
        &model,
        Some(&record(Some(false))),
        Some(&settings)
    ));
}

#[test]
fn filter_and_snapshot_round_trip_old_and_decisions_only_models() {
    let raw = json!({"fixture":{"npm":catalogue::PACKAGE_FORMATS[0].0,"api":"http://127.0.0.1:1", "models":{
        "judge":{"id":"judge","modalities":{"output":["decisions"]},"decisions_path":"/judge"},
        "raw":{"id":"raw","output_modalities":["decisions"]}
    }}});
    let (cat, _) = catalogue::filter(&raw).unwrap();
    assert_eq!(cat.providers[0].models[0].output_modalities, ["decisions"]);
    assert_eq!(
        cat.providers[0].models[0].decisions_path.as_deref(),
        Some("/judge")
    );
    let text = catalogue::to_snapshot(&cat).unwrap();
    assert_eq!(serde_json::from_str::<Catalogue>(&text).unwrap(), cat);
    let old: CatalogueModel =
        serde_json::from_value(json!({"id":"old","context":0,"max_output":0})).unwrap();
    assert!(old.output_modalities.is_empty());
    assert!(old.decisions_path.is_none());
    assert!(
        serde_json::to_value(old)
            .unwrap()
            .get("decisions_path")
            .is_none()
    );
}

#[tokio::test]
async fn provider_check_probes_flags_and_bare_role_models_and_accounts_for_spend() {
    let mut lines = Vec::new();
    for (body, ok) in [
        (PROBE.to_string(), true),
        (PROBE.replace("\"noul\":0.9", "\"noul\":0.2"), false),
    ] {
        let server = Server::start(vec![
            Reply::status(200, "{\"data\":[{\"id\":\"judge\"}]}"),
            Reply::status(200, &body),
        ])
        .await;
        let cat = catalogue(&server.base);
        let entry = entry(&server.base);
        let roles = vec!["bare".into()];
        let report = probe::check_provider_with_decisions(
            &entry,
            None,
            &ProbeOptions {
                attempts: 1,
                timeout: Duration::from_secs(5),
                ..Default::default()
            },
            SystemTime::now(),
            &DecisionsProbe {
                catalogue: &cat,
                settings: None,
                models: &roles,
            },
        )
        .await;
        let mut file = CapabilityFile::default();
        report.apply(&mut file);
        assert_eq!(file.get("fixture", "judge").unwrap().decisions, Some(ok));
        assert_eq!(file.get("fixture", "bare").unwrap().decisions, Some(ok));
        assert_eq!(report.decisions.len(), 2);
        assert_eq!(server.requests().len(), 3);
        assert_eq!(report.tokens().input, 20);
        assert_eq!(report.tokens().cost_usd, Some(0.00002));
        let mut outcome = report
            .decisions
            .iter()
            .find(|d| d.model == "judge")
            .unwrap()
            .clone();
        outcome.latency_ms = 123;
        lines.push(outcome.line());
        if !ok {
            assert!(
                file.get("fixture", "judge")
                    .unwrap()
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("noul")
            );
        }
    }
    assert_eq!(
        lines.join("\n"),
        include_str!("fixtures/decisions/check.txt").trim()
    );
}
