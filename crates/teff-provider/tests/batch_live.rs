use std::collections::BTreeMap;

use serde_json::Value;
use teff_provider::batch::{BatchClient, BatchRequest, BatchState};
use teff_provider::{CacheTtl, Capabilities, ChatRequest, Message, ModelEntry, ProviderEntry};
use teff_provider::{Secret, ToolChoice, WireFormat};

#[tokio::test]
async fn live_batch_lifecycle() {
    if std::env::var("TEFF_LIVE_BATCH").as_deref() != Ok("1") {
        return;
    }
    let config: Value =
        serde_json::from_str(include_str!("fixtures/batch/providers.json")).unwrap();
    let row = &config["chat"];
    let model = ModelEntry {
        id: std::env::var("TEFF_LIVE_BATCH_MODEL")
            .unwrap_or_else(|_| row["model"].as_str().unwrap().into()),
        format: WireFormat::ChatCompletions,
        base_url: None,
        context: 0,
        max_output: 0,
        price: None,
        caps: Capabilities::default(),
    };
    let key_env = row["key_env"].as_str().unwrap();
    let key = Secret::new(std::env::var(key_env).expect("live batch key variable must be set"));
    let entry = ProviderEntry {
        id: row["id"].as_str().unwrap().into(),
        name: "live batch".into(),
        base_url: row["live_base"].as_str().unwrap().into(),
        key_env: vec![key_env.into()],
        format: model.format,
        local: false,
        headers: BTreeMap::new(),
        models: vec![model.clone()],
    };
    let c = BatchClient::new(entry, Some(key), &model).unwrap();
    let h = c
        .submit(&[BatchRequest {
            custom_id: "live-check".into(),
            request: ChatRequest {
                model: model.id,
                system: Vec::new(),
                messages: vec![Message::user("Reply with ok.")],
                tools: Vec::new(),
                tool_choice: ToolChoice::Auto,
                cache: Vec::new(),
                max_output: Some(64),
                effort: None,
                parallel_tools: None,
                session: None,
                cache_ttl: CacheTtl::FiveMinutes,
            },
        }])
        .await
        .unwrap();
    let state = c.poll(&h).await;
    let cancelled = c.cancel(&h).await;
    if matches!(state.as_ref().unwrap(), BatchState::Ended) {
        let results = c.fetch(&h).await.unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].outcome.is_ok());
    }
    cancelled.unwrap();
}
