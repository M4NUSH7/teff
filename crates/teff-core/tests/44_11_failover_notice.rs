use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde_json::json;
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow};
use teff_core::models::{Models, RoleModels};
use teff_core::providers::registry;
use teff_core::testing::ScriptedProvider;
use teff_provider::fallback::ModelKey;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret, tag};
use teff_provider::{Provider, ProviderError};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";

/// A keychain in memory.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        self.entries.lock().unwrap().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    vault: Arc<OsVault>,
    models: RoleModels,
}

fn build(failover: bool, state_file: PathBuf, vault: Arc<OsVault>) -> RoleModels {
    let mut config = Config::default();
    config.providers.insert(
        "fa".into(),
        ProviderCfg {
            base_url: Some("http://127.0.0.1:1/v1".into()),
            format: Some(WireFormat::ChatCompletions),
            key_failover: failover,
            ..Default::default()
        },
    );
    let workflow: Workflow = serde_json::from_value(json!({"version": 1, "roles": {"orchestrator": ["fa/one"]}})).unwrap();
    let settings = Arc::new(Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let dummy = ScriptedProvider::new(vec![]);
    RoleModels::from_parts(
        settings,
        registry,
        state_file,
        Arc::new(move |_e, _m, _k| Ok(Arc::new(dummy.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    )
    .with_key_vault(vault)
}

/// Provider `fa` with two named keys, `default` active, and `key_failover` as given.
fn fixture(failover: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("home").join("credentials.json");
    let vault = Arc::new(OsVault::with_keychain(credentials, Box::new(FakeKeychain::default())));
    vault.set("fa", &Secret::new(K1)).unwrap();
    vault.set_named("fa", "work", &Secret::new(K2)).unwrap();
    let models = build(failover, dir.path().join("cache").join("exhausted.json"), vault.clone());
    Fixture { _dir: dir, vault, models }
}

fn limited() -> (ModelKey, ProviderError) {
    (ModelKey { provider: "fa".into(), model: "one".into() }, ProviderError::RateLimited { reset: None })
}

#[test]
fn rate_limit_with_failover_off_changes_nothing() {
    let f = fixture(false);
    let (key, error) = limited();
    f.models.report(&key, &error);
    assert_eq!(f.vault.active("fa"), "default");
    assert!(f.models.take_notices().is_empty());
}

#[test]
fn rate_limit_with_failover_on_switches_and_notes() {
    let f = fixture(true);
    let (key, error) = limited();
    f.models.report(&key, &error);
    assert_eq!(f.vault.active("fa"), "work");
    let want = format!(
        "keys: fa switched to key work ({}) after a rate limit; a key on another account bills that account",
        tag(&Secret::new(K2))
    );
    assert_eq!(f.models.take_notices(), [want]);
    assert!(f.models.take_notices().is_empty(), "a notice is given once");
}

#[test]
fn notice_never_contains_a_key() {
    let f = fixture(true);
    let (key, error) = limited();
    f.models.report(&key, &error);
    let notices = f.models.take_notices().join("\n");
    assert!(notices.contains(&tag(&Secret::new(K2))), "{notices}");
    for secret in [K1, K2] {
        assert!(!notices.contains(secret), "a key reached the notice");
    }
}
