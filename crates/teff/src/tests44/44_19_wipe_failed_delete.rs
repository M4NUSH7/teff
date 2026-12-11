//! `/wipe-credentials` keeps its key index and migration marker while a key could not be removed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use teff_core::config::TeffHome;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault, Secret};

use crate::commands_creds::Scan;

const P_DEFAULT: &str = "sk-fixture-p-default-0001";
const P_WORK: &str = "sk-fixture-p-work-0002";
const Q_DEFAULT: &str = "sk-fixture-q-default-0003";

/// A keychain in memory whose delete fails for `stuck`.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<HashMap<String, String>>>,
    stuck: Option<&'static str>,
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
        if self.stuck == Some(account) {
            return Err("keychain: access denied".into());
        }
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

/// A scan over a fresh home and project with `keychain` behind the vault.
fn scan_over(tmp: &Path, keychain: FakeKeychain) -> Scan {
    let home = TeffHome::at(tmp.join("teff-home"));
    let launch = tmp.join("proj");
    std::fs::create_dir_all(home.root()).unwrap();
    std::fs::create_dir_all(&launch).unwrap();
    let vault: Arc<dyn KeyVault + Send + Sync> =
        Arc::new(OsVault::with_keychain(home.credentials_json(), Box::new(keychain)));
    Scan { home, launch, vault, env: Arc::new(|_| None) }
}

/// `p:default`, `p:work` and `q:default`.
fn fill(scan: &Scan) {
    scan.vault.set("p", &Secret::new(P_DEFAULT)).unwrap();
    scan.vault.set_named("p", "work", &Secret::new(P_WORK)).unwrap();
    scan.vault.set("q", &Secret::new(Q_DEFAULT)).unwrap();
}

fn index_files(scan: &Scan) -> (PathBuf, PathBuf) {
    (scan.home.credentials_json().with_file_name("key-names.json"), scan.home.root().join("key-migration.json"))
}

#[test]
fn t44_19_a_failed_delete_keeps_the_index_and_the_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let scan = scan_over(tmp.path(), FakeKeychain { stuck: Some("p:work"), ..Default::default() });
    fill(&scan);
    let (names, marker) = index_files(&scan);
    std::fs::write(&marker, "{}\n").unwrap();
    assert!(names.exists(), "the fixture lists its names");

    let (out, _) = scan.wipe();

    assert!(names.exists() && marker.exists(), "{out:?}");
    for file in [&names, &marker] {
        let line = format!("kept {}: a key could not be removed", file.display());
        assert!(out.contains(&line), "{out:?}");
    }
    assert!(out.iter().any(|l| l.starts_with("could not remove the key of ")), "{out:?}");
    let printed = out.join("\n");
    for key in [P_DEFAULT, P_WORK, Q_DEFAULT] {
        assert!(!printed.contains(key), "a key reached the output");
    }
}

#[test]
fn t44_19_no_failed_delete_still_removes_both() {
    let tmp = tempfile::tempdir().unwrap();
    let scan = scan_over(tmp.path(), FakeKeychain::default());
    fill(&scan);
    let (names, marker) = index_files(&scan);
    std::fs::write(&marker, "{}\n").unwrap();

    let (out, _) = scan.wipe();

    assert!(!names.exists() && !marker.exists(), "{out:?}");
    assert!(!out.iter().any(|l| l.starts_with("kept ")), "{out:?}");
}
