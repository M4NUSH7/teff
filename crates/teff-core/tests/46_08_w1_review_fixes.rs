//! 46-08: under Quality, the reviewer list follows the implementor in force at pick time.

use std::sync::Arc;
use std::time::SystemTime;

use serde_json::json;
use teff_core::config::{
    Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow,
};
use teff_core::models::{Models, RoleModels};
use teff_core::protocol::Role;
use teff_core::providers::registry;
use teff_core::testing::ScriptedProvider;
use teff_provider::fallback::ModelKey;
use teff_provider::{Provider, Secret};
use tempfile::TempDir;

fn key(s: &str) -> ModelKey {
    let (provider, model) = s.split_once('/').unwrap();
    ModelKey {
        provider: provider.into(),
        model: model.into(),
    }
}

/// Two vendors, `fa` and `fb`; the implementor is on `fa` and the reviewer list starts with it.
fn settings() -> Settings {
    let mut config = Config::default();
    for (id, base) in [
        ("fa", "http://127.0.0.1:1/v1"),
        ("fb", "http://127.0.0.1:2/v1"),
    ] {
        let mut p = ProviderCfg {
            base_url: Some(base.into()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        };
        for m in ["m", "n"] {
            p.models.insert(m.into(), Default::default());
        }
        config.providers.insert(id.into(), p);
    }
    let workflow: Workflow = serde_json::from_value(json!({
        "version": 1,
        "profile": "quality",
        "roles": {"implementor": ["fa/m"], "reviewer": ["fa/n", "fb/n"]},
    }))
    .unwrap();
    Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn role_models(tmp: &TempDir) -> RoleModels {
    let s = settings();
    let reg = registry(&s.config, teff_provider::catalogue::embedded()).unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    RoleModels::from_parts(
        Arc::new(s),
        reg,
        tmp.path().join("cache").join("exhausted.json"),
        Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
}

fn reviewer(models: &RoleModels) -> ModelKey {
    models.pick(Role::Reviewer).unwrap().key
}

#[test]
fn an_implementor_change_reorders_the_reviewer_list() {
    let tmp = tempfile::tempdir().unwrap();
    let models = role_models(&tmp);
    assert_eq!(reviewer(&models), key("fb/n"));
    models
        .set_override(Role::Implementor, Some(key("fb/m")))
        .unwrap();
    assert_eq!(reviewer(&models), key("fa/n"));
}

#[test]
fn clearing_the_implementor_override_reorders_too() {
    let tmp = tempfile::tempdir().unwrap();
    let models = role_models(&tmp);
    models
        .set_override(Role::Implementor, Some(key("fb/m")))
        .unwrap();
    assert_eq!(reviewer(&models), key("fa/n"));
    models.set_override(Role::Implementor, None).unwrap();
    assert_eq!(reviewer(&models), key("fb/n"));
}
