use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use teff_provider::ProviderSettings;
use teff_provider::key_failover::Failover;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";
const K3: &str = "sk-fixture-third-key-0003";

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

/// A folder under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("teff-failover-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn vault(&self) -> OsVault {
        OsVault::with_keychain(self.0.join("home").join("credentials.json"), Box::new(FakeKeychain::default()))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn settings_parse_key_failover_default_false() {
    let absent: ProviderSettings = serde_json::from_str("{}").unwrap();
    assert!(!absent.key_failover);
    let on: ProviderSettings = serde_json::from_str(r#"{"key_failover": true}"#).unwrap();
    assert!(on.key_failover);
}

#[test]
fn next_wraps_and_skips_limited_names() {
    let scratch = Scratch::new();
    let vault = scratch.vault();
    vault.set("p", &Secret::new(K1)).unwrap();
    vault.set_named("p", "work", &Secret::new(K2)).unwrap();
    vault.set_named("p", "spare", &Secret::new(K3)).unwrap();
    assert_eq!(vault.names("p"), ["default", "work", "spare"]);
    let failover = Failover::new();
    let t0 = Instant::now();

    assert_eq!(failover.next(&vault, "p", t0).as_deref(), Some("work"));
    vault.set_active("p", "work").unwrap();
    assert_eq!(failover.next(&vault, "p", t0).as_deref(), Some("spare"));
    vault.set_active("p", "spare").unwrap();
    assert_eq!(failover.next(&vault, "p", t0), None, "default and work are still limited");
    let almost = t0 + Duration::from_secs(59);
    assert_eq!(failover.next(&vault, "p", almost), None, "a limited name waits its 60 s");
    let later = t0 + Duration::from_secs(61);
    assert_eq!(failover.next(&vault, "p", later).as_deref(), Some("default"), "the list wraps");
}

#[test]
fn single_key_never_fails_over() {
    let scratch = Scratch::new();
    let vault = scratch.vault();
    vault.set("p", &Secret::new(K1)).unwrap();
    let failover = Failover::new();
    let t0 = Instant::now();
    assert_eq!(failover.next(&vault, "p", t0), None);
    assert_eq!(failover.next(&vault, "p", t0 + Duration::from_secs(120)), None);
    assert_eq!(failover.next(&vault, "no-keys", t0), None, "a provider with no keys has nothing to switch to");
}
