//! `/wipe-credentials` and named keys: every named key goes, no key text is printed, the command stays user only.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use teff_core::commands::Command;
use teff_core::config::TeffHome;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret};

use crate::commands_creds::{Scan, WipeCredentials};

const P_DEFAULT: &str = "sk-fixture-p-default-0001";
const P_WORK: &str = "sk-fixture-p-work-0002";
const Q_DEFAULT: &str = "sk-fixture-q-default-0003";

/// A keychain in memory.
#[derive(Clone, Default)]
struct FakeKeychain(Arc<Mutex<HashMap<String, String>>>);

impl FakeKeychain {
    fn accounts(&self) -> Vec<String> {
        let mut accounts: Vec<String> = self.0.lock().unwrap().keys().cloned().collect();
        accounts.sort();
        accounts
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        self.0.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().remove(account).is_some())
    }
}

/// A scan over a fresh home and project with the fake keychain behind the vault.
fn scan_over(tmp: &Path) -> (Scan, FakeKeychain) {
    let home = TeffHome::at(tmp.join("teff-home"));
    let launch = tmp.join("proj");
    std::fs::create_dir_all(home.root()).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    let keychain = FakeKeychain::default();
    let vault: Arc<dyn KeyVault + Send + Sync> =
        Arc::new(OsVault::with_keychain(home.credentials_json(), Box::new(keychain.clone())));
    (Scan { home, launch, vault, env: Arc::new(|_| None) }, keychain)
}

/// `p:default`, `p:work` and `q:default`.
fn fill(scan: &Scan) {
    scan.vault.set("p", &Secret::new(P_DEFAULT)).unwrap();
    scan.vault.set_named("p", "work", &Secret::new(P_WORK)).unwrap();
    scan.vault.set("q", &Secret::new(Q_DEFAULT)).unwrap();
}

#[test]
fn t44_11_wipe_removes_every_named_key() {
    let tmp = tempfile::tempdir().unwrap();
    let (scan, keychain) = scan_over(tmp.path());
    fill(&scan);
    let names = scan.home.credentials_json().with_file_name("key-names.json");
    let marker = scan.home.root().join("key-migration.json");
    std::fs::write(&marker, "{}\n").unwrap();
    assert!(names.exists(), "the fixture lists its names");

    let (out, _) = scan.wipe();

    assert!(keychain.accounts().is_empty(), "{:?}", keychain.accounts());
    assert!(scan.vault.names("p").is_empty() && scan.vault.names("q").is_empty());
    assert!(!names.exists());
    assert!(!marker.exists());
    assert!(out.contains(&"removed 2 key(s) of p".to_string()), "{out:?}");
    assert!(out.contains(&"removed 1 key(s) of q".to_string()), "{out:?}");
    let marker_line = out.iter().any(|l| l.starts_with("removed ") && l.contains("key-migration.json"));
    assert!(marker_line, "{out:?}");
}

#[test]
fn t44_11_wipe_output_has_no_key_text() {
    let tmp = tempfile::tempdir().unwrap();
    let (scan, _) = scan_over(tmp.path());
    fill(&scan);

    let (out, _) = scan.wipe();

    assert!(out.contains(&"removed 2 key(s) of p".to_string()), "the wipe reports the keys it removed: {out:?}");
    let printed = out.join("\n");
    for key in [P_DEFAULT, P_WORK, Q_DEFAULT] {
        assert!(!printed.contains(key), "a key reached the output");
    }
}

#[test]
fn t44_11_wipe_finds_keychain_only_named_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let (scan, keychain) = scan_over(tmp.path());
    scan.vault.set("kc", &Secret::new(P_DEFAULT)).unwrap();
    scan.vault.set_named("kc", "spare", &Secret::new(P_WORK)).unwrap();
    assert_eq!(keychain.accounts(), ["kc:default", "kc:spare"]);
    assert!(!scan.home.credentials_json().exists(), "no file copy: the keys are only in the keychain");

    scan.wipe();

    assert!(keychain.accounts().is_empty(), "{:?}", keychain.accounts());
    assert!(scan.vault.names("kc").is_empty());
}

#[test]
fn t44_11_wipe_stays_user_only() {
    let launch = include_str!("../launch.rs");
    let (interactive, headless) = launch.split_once("pub async fn headless").expect("headless launch");
    assert_eq!(interactive.matches("commands_creds::register").count(), 1);
    assert_eq!(headless.matches("commands_creds").count(), 0);
    let tmp = tempfile::tempdir().unwrap();
    let (scan, _) = scan_over(tmp.path());
    let command = WipeCredentials::new(scan.home.clone(), scan.launch.clone(), scan.vault.clone(), Arc::new(|_| None));
    assert_eq!(command.spec().name, "wipe-credentials");
}
