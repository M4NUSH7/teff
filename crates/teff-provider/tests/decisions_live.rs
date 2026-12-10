use std::collections::BTreeMap;
use std::time::Duration;

use teff_provider::decisions::{self, DecisionsClient, DecisionsData, judge_capable, resolve_url};
use teff_provider::{Registry, Secret};

#[tokio::test]
async fn live_choice_and_noul() {
    if std::env::var("TEFF_LIVE_DECISIONS").as_deref() != Ok("1") {
        eprintln!(
            "skip: live decisions require TEFF_LIVE_DECISIONS=1 and the provider key variable"
        );
        return;
    }
    let data = DecisionsData::default();
    let Some(provider) = std::env::var("TEFF_LIVE_DECISIONS_PROVIDER")
        .ok()
        .or_else(|| data.providers.keys().next().cloned())
    else {
        eprintln!("skip: set TEFF_LIVE_DECISIONS_PROVIDER");
        return;
    };
    let catalogue = teff_provider::catalogue::embedded();
    let registry = Registry::from_catalogue(catalogue, &BTreeMap::new()).unwrap();
    let Some(entry) = registry.provider(&provider) else {
        eprintln!("skip: provider is absent from the catalogue");
        return;
    };
    let Some(key) = entry.key_env.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|k| !k.is_empty())
            .map(Secret::new)
    }) else {
        eprintln!("skip: provider key variable is not set");
        return;
    };
    let model = std::env::var("TEFF_LIVE_DECISIONS_MODEL").ok().or_else(|| {
        catalogue
            .provider(&provider)?
            .models
            .iter()
            .find(|m| judge_capable(m, None, None))
            .map(|m| m.id.clone())
    });
    let Some(model) = model else {
        eprintln!("skip: set TEFF_LIVE_DECISIONS_MODEL to a reachable decisions model");
        return;
    };
    let cat_model = catalogue.provider(&provider).and_then(|p| p.model(&model));
    let served = entry.model_or_default(&model);
    let url = resolve_url(
        entry.base_for(&served),
        cat_model.and_then(|m| m.decisions_path.as_deref()),
        &data,
        &provider,
    );
    let client = DecisionsClient::new(Duration::from_secs(90)).unwrap();
    let report = decisions::probe(&client, entry, Some(&key), &model, &url).await;
    assert!(report.ok, "{}", report.line());
}
