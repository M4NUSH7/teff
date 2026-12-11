//! Key failover leaves a key variable alone: while the provider's variable holds a value, no switch is made.
#![allow(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

use serde_json::json;
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow};
use teff_core::models::{Models, RoleModels};
use teff_core::providers::registry;
use teff_core::testing::ScriptedProvider;
use teff_provider::fallback::ModelKey;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret};
use teff_provider::{Provider, ProviderError};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";
const ENV_KEY: &str = "TEFF_TEST_44_19_ENV_KEY";

// The variable is process-wide: the two tests take turns.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn env_lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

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

fn build(state_file: PathBuf, vault: Arc<OsVault>) -> RoleModels {
    let mut config = Config::default();
    config.providers.insert(
        "fa".into(),
        ProviderCfg {
            base_url: Some("http://127.0.0.1:1/v1".into()),
            format: Some(WireFormat::ChatCompletions),
            key_env: Some(ENV_KEY.into()),
            key_failover: true,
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

/// Provider `fa` with two named keys, `default` active, failover on, and `ENV_KEY` as its key variable.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("home").join("credentials.json");
    let vault = Arc::new(OsVault::with_keychain(credentials, Box::new(FakeKeychain::default())));
    vault.set("fa", &Secret::new(K1)).unwrap();
    vault.set_named("fa", "work", &Secret::new(K2)).unwrap();
    let models = build(dir.path().join("cache").join("exhausted.json"), vault.clone());
    Fixture { _dir: dir, vault, models }
}

fn limited() -> (ModelKey, ProviderError) {
    (ModelKey { provider: "fa".into(), model: "one".into() }, ProviderError::RateLimited { reset: None })
}

#[test]
fn t44_19_a_set_key_variable_means_no_switch_and_no_notice() {
    let _turn = env_lock();
    // SAFETY: the lock above serialises every test of this binary that reads or writes the variable.
    unsafe { std::env::set_var(ENV_KEY, "sk-env-key-0003") };
    let f = fixture();
    let (key, error) = limited();
    f.models.report(&key, &error);
    unsafe { std::env::remove_var(ENV_KEY) };
    assert_eq!(f.vault.active("fa"), "default");
    assert!(f.models.take_notices().is_empty());
}

#[test]
fn t44_19_an_unset_key_variable_still_switches() {
    let _turn = env_lock();
    // SAFETY: as above.
    unsafe { std::env::remove_var(ENV_KEY) };
    let f = fixture();
    let (key, error) = limited();
    f.models.report(&key, &error);
    assert_eq!(f.vault.active("fa"), "work");
    assert_eq!(f.models.take_notices().len(), 1);
}
