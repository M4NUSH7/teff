//! A rate-limit report switches keys only for the key the request used, and every caller of `Models::report` shows the notice.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use commands_common::{Env, findings, finish, start, until};
use serde_json::json;
use teff_core::batch::{ApiFactory, BatchCommand};
use teff_core::config::{Config, Instructions, Provider as ProviderCfg, Settings, TrustState, WireFormat, Workflow};
use teff_core::models::{Models, PickError, RoleModels};
use teff_core::protocol::{Event, Op, Role};
use teff_core::providers::registry;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step, engine_with};
use teff_core::utility::{self, UtilityError};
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
    models: Arc<RoleModels>,
}

fn build(state_file: PathBuf, vault: Option<Arc<OsVault>>, provider: ScriptedProvider) -> RoleModels {
    let mut config = Config::default();
    config.providers.insert(
        "fa".into(),
        ProviderCfg {
            base_url: Some("http://127.0.0.1:1/v1".into()),
            format: Some(WireFormat::ChatCompletions),
            key_failover: true,
            ..Default::default()
        },
    );
    let workflow: Workflow = serde_json::from_value(json!({"version": 1, "roles": {"default": ["fa/one"]}})).unwrap();
    let settings = Arc::new(Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let registry = registry(&settings.config, teff_provider::catalogue::embedded()).unwrap();
    let models = RoleModels::from_parts(
        settings,
        registry,
        state_file,
        Arc::new(move |_e, _m, _k| Ok(Arc::new(provider.clone()) as Arc<dyn Provider>)),
        Arc::new(|_| Some(Secret::new("k"))),
        Arc::new(SystemTime::now),
    );
    match vault {
        Some(vault) => models.with_key_vault(vault),
        None => models,
    }
}

/// Provider `fa` with two named keys, `default` active, failover on, and a provider that plays `steps`.
fn fixture(steps: Vec<Step>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let credentials = dir.path().join("home").join("credentials.json");
    let vault = Arc::new(OsVault::with_keychain(credentials, Box::new(FakeKeychain::default())));
    vault.set("fa", &Secret::new(K1)).unwrap();
    vault.set_named("fa", "work", &Secret::new(K2)).unwrap();
    let models = build(dir.path().join("cache").join("exhausted.json"), Some(vault.clone()), ScriptedProvider::steps(steps));
    Fixture { _dir: dir, vault, models: Arc::new(models) }
}

fn without_vault() -> (tempfile::TempDir, RoleModels) {
    let dir = tempfile::tempdir().unwrap();
    let models = build(dir.path().join("cache").join("exhausted.json"), None, ScriptedProvider::new(vec![]));
    (dir, models)
}

fn limited() -> (ModelKey, ProviderError) {
    (ModelKey { provider: "fa".into(), model: "one".into() }, ProviderError::RateLimited { reset: None })
}

fn notice() -> String {
    format!(
        "keys: fa switched to key work ({}) after a rate limit; a key on another account bills that account",
        tag(&Secret::new(K2))
    )
}

#[test]
fn a_report_for_a_key_no_longer_active_changes_nothing() {
    let f = fixture(vec![]);
    let (key, error) = limited();
    f.models.pick(Role::Orchestrator).unwrap();
    f.models.report_used(&key, Some("default"), &error);
    assert_eq!(f.vault.active("fa"), "work");
    assert_eq!(f.models.take_notices(), [notice()]);
    // The same report again: that request used a key that is not active now.
    f.models.pick(Role::Orchestrator).unwrap();
    f.models.report_used(&key, Some("default"), &error);
    assert_eq!(f.vault.active("fa"), "work");
    assert!(f.models.take_notices().is_empty(), "no second notice");
    assert!(f.models.pick(Role::Orchestrator).is_ok(), "the fallback was not fed");
}

#[test]
fn a_report_for_the_active_key_switches_once() {
    let f = fixture(vec![]);
    let (key, error) = limited();
    f.models.pick(Role::Orchestrator).unwrap();
    let used = f.models.key_in_use(&key);
    assert_eq!(used.as_deref(), Some("default"));
    f.models.report_used(&key, used.as_deref(), &error);
    assert_eq!(f.vault.active("fa"), "work");
    assert_eq!(f.models.take_notices(), [notice()]);
    // A second report from the same request changes nothing more.
    f.models.report_used(&key, used.as_deref(), &error);
    assert_eq!(f.vault.active("fa"), "work");
    assert!(f.models.take_notices().is_empty());
}

#[test]
fn key_in_use_is_the_key_at_connect_time() {
    let f = fixture(vec![]);
    let (key, error) = limited();
    assert_eq!(f.models.key_in_use(&key), None, "nothing is connected yet");
    f.models.pick(Role::Orchestrator).unwrap();
    assert_eq!(f.models.key_in_use(&key).as_deref(), Some("default"));
    f.models.report_used(&key, Some("default"), &error);
    assert_eq!(f.models.key_in_use(&key), None, "a provider dropped by a switch drops its name");
    f.models.pick(Role::Orchestrator).unwrap();
    assert_eq!(f.models.key_in_use(&key).as_deref(), Some("work"));
}

#[test]
fn no_vault_reports_as_before() {
    let (key, error) = limited();
    for via_report_used in [false, true] {
        let (_dir, models) = without_vault();
        models.pick(Role::Orchestrator).unwrap();
        assert_eq!(models.key_in_use(&key), None, "with no vault nothing is recorded");
        if via_report_used {
            models.report_used(&key, None, &error);
        } else {
            models.report(&key, &error);
        }
        assert!(models.take_notices().is_empty());
        assert!(matches!(models.pick(Role::Orchestrator), Err(PickError::Exhausted { .. })), "the fallback heard the report");
    }
}

#[tokio::test]
async fn utility_failure_carries_the_notice() {
    let f = fixture(vec![Step::Fail(ProviderError::RateLimited { reset: None })]);
    let result = utility::complete(&*f.models, Role::Utility, "system", "prompt", 100, None).await;
    match result {
        Err(UtilityError::FailedOver { error, notices }) => {
            assert_eq!(error, ProviderError::RateLimited { reset: None });
            assert_eq!(notices, [notice()]);
        }
        other => panic!("expected FailedOver, got {other:?}"),
    }
    assert!(f.models.take_notices().is_empty(), "the notice left with the error");
    assert_eq!(f.vault.active("fa"), "work");
}

#[tokio::test]
async fn batch_drains_notices_after_report() {
    let env = Env::new();
    let f = fixture(vec![Step::Fail(ProviderError::RateLimited { reset: None })]);
    let models = f.models.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
        let batch = b.get::<BatchCommand>().expect("batch is installed");
        batch.set_poll(Duration::from_millis(10));
        let factory: ApiFactory = Arc::new(|_, _| None);
        batch.set_factory(factory);
    });
    start(&mut front).await;
    std::fs::write(env.root.join("tasks.txt"), "A\n---\nB").unwrap();
    front.ops.send(Op::SlashCommand { name: "batch".into(), args: "run tasks.txt".into() }).await.unwrap();
    let seen = until(&mut front, |e| matches!(e, Event::Error { message } if message.to_lowercase().contains("batch"))).await;
    assert!(findings(&seen).contains(&notice()), "the notice is a finding: {seen:?}");
    assert!(f.models.take_notices().is_empty(), "nothing is left queued");
    assert_eq!(f.vault.active("fa"), "work");
    finish(front, handle).await;
}
